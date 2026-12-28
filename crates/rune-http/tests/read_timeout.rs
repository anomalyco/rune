//! Integration tests for per-read body idle timeouts (`ClientConfig::read_timeout` / `Request::read_timeout`).

#![forbid(unsafe_code)]

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rune_http::{Client, ClientConfig, Error, ProxyConfig, Request, read_head};

#[allow(clippy::disallowed_methods)] // `rune-http` is a zero-dep crate without `rune-core`
fn monotonic_now() -> Instant {
    Instant::now()
}

fn spawn_once<F>(handler: F) -> (u16, thread::JoinHandle<()>)
where
    F: FnOnce(TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
        handler(stream);
    });
    (port, handle)
}

fn read_request_head(stream: &mut TcpStream) -> String {
    let mut seed = Vec::new();
    let raw = read_head(stream, &mut seed, 64 * 1024).expect("read request head");
    String::from_utf8(raw).expect("UTF-8 request head")
}

#[test]
fn read_timeout_resets_on_each_chunk_and_outlives_idle_limit_without_total_timeout() {
    let chunks = [b"aaaa", b"bbbb", b"cccc", b"dddd", b"eeee", b"ffff"];
    let total_len: usize = chunks.iter().map(|c| c.len()).sum();
    let (port, server) = spawn_once(move |mut sock| {
        let _ = read_request_head(&mut sock);
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\n\r\n");
        sock.write_all(head.as_bytes()).expect("write headers");
        sock.flush().ok();
        for chunk in chunks {
            thread::sleep(Duration::from_millis(45));
            sock.write_all(chunk).expect("write chunk");
            sock.flush().ok();
        }
    });

    // Total transfer takes ~270 ms (> 140 ms idle limit), with no total timeout.
    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .connect_timeout(Some(Duration::from_secs(5)))
            .header_timeout(Some(Duration::from_secs(5)))
            .timeout(None),
    );
    let req = Request::get(format!("http://127.0.0.1:{port}/slow"))
        .read_timeout(Duration::from_millis(140));
    let started = monotonic_now();
    let resp = client.send(&req).expect("headers ok");
    let body = resp.read_to_end_limited(1024).expect("slow trickle must finish");
    assert_eq!(body, b"aaaabbbbccccddddeeeeffff");
    assert!(
        started.elapsed() >= Duration::from_millis(200),
        "transfer should outlive the 140 ms per-read idle timeout"
    );
    server.join().expect("server thread");
}

#[test]
fn read_timeout_aborts_stalled_fixed_and_chunked_bodies() {
    for chunked in [false, true] {
        let (done_tx, done_rx) = mpsc::channel();
        let (port, server) = spawn_once(move |mut sock| {
            let _ = read_request_head(&mut sock);
            if chunked {
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
                )
                .expect("write chunk");
            } else {
                sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhello")
                    .expect("write partial body");
            }
            sock.flush().ok();
            done_rx.recv_timeout(Duration::from_secs(5)).ok();
        });

        let client = Client::with_config(
            ClientConfig::new()
                .proxy(ProxyConfig::None)
                .connect_timeout(Some(Duration::from_secs(5)))
                .header_timeout(Some(Duration::from_secs(5)))
                .timeout(None),
        );
        let req = Request::get(format!("http://127.0.0.1:{port}/stall"))
            .read_timeout(Duration::from_millis(100));
        let mut resp = client.send(&req).expect("headers ok");
        let mut first = [0u8; 5];
        resp.body().read_exact(&mut first).expect("initial 5 bytes");
        assert_eq!(&first, b"hello");

        let stalled_at = monotonic_now();
        let mut rest = [0u8; 16];
        let err = resp
            .body()
            .read(&mut rest)
            .expect_err("stalled body must fail after idle timeout");
        let elapsed = stalled_at.elapsed();
        assert_eq!(err.kind(), ErrorKind::TimedOut, "chunked={chunked}, err={err}");
        assert!(
            elapsed < Duration::from_secs(2),
            "chunked={chunked}: idle timeout took too long ({elapsed:?})"
        );
        done_tx.send(()).ok();
        server.join().expect("server thread");
    }
}

#[test]
fn read_timeout_and_total_timeout_enforce_whichever_expires_first() {
    // 1) Total timeout expires first even while bytes keep trickling faster than read_timeout.
    let (done_tx, done_rx) = mpsc::channel();
    let (port, server) = spawn_once(move |mut sock| {
        let _ = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n")
            .expect("write headers");
        sock.flush().ok();
        for _ in 0..40 {
            if done_rx.try_recv().is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(35));
            if sock.write_all(b"x").is_err() {
                break;
            }
            sock.flush().ok();
        }
    });

    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .timeout(None),
    );
    let req = Request::get(format!("http://127.0.0.1:{port}/total"))
        .timeout(Duration::from_millis(180))
        .read_timeout(Duration::from_millis(300));
    let started = monotonic_now();
    let resp = client.send(&req).expect("headers ok");
    let err = resp
        .read_to_end_limited(2048)
        .expect_err("total timeout must cap slow trickle");
    assert!(err.is_timeout(), "expected timeout, got {err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "total timeout took too long ({:?})",
        started.elapsed()
    );
    done_tx.send(()).ok();
    server.join().expect("server thread");

    // 2) Idle read_timeout expires first when total timeout is much longer.
    let (done_tx2, done_rx2) = mpsc::channel();
    let (port2, server2) = spawn_once(move |mut sock| {
        let _ = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhi")
            .expect("write headers");
        sock.flush().ok();
        done_rx2.recv_timeout(Duration::from_secs(5)).ok();
    });
    let req2 = Request::get(format!("http://127.0.0.1:{port2}/idle"))
        .timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_millis(90));
    let started2 = monotonic_now();
    let resp2 = client.send(&req2).expect("headers ok");
    let err2 = resp2
        .read_to_end_limited(1024)
        .expect_err("idle timeout must abort before 10 s total timeout");
    assert!(err2.is_timeout(), "expected timeout, got {err2:?}");
    assert!(
        started2.elapsed() < Duration::from_secs(2),
        "idle timeout took too long ({:?})",
        started2.elapsed()
    );
    done_tx2.send(()).ok();
    server2.join().expect("server thread");
}

#[test]
fn zero_and_sub_millisecond_read_timeout_fail_promptly_and_defaults_unchanged() {
    let default_cfg = ClientConfig::default();
    assert_eq!(default_cfg.read_timeout, None);

    // Zero read_timeout returns Error::Timeout immediately without InvalidInput.
    let client = Client::with_config(ClientConfig::new().proxy(ProxyConfig::None).timeout(None));
    let err = client
        .send(&Request::get("http://127.0.0.1:1/zero").read_timeout(Duration::ZERO))
        .expect_err("zero read_timeout must fail");
    assert!(matches!(err, Error::Timeout(_)), "expected Timeout, got {err:?}");

    // Sub-millisecond read_timeout clamps to MIN_SOCKET_TIMEOUT rather than SO_RCVTIMEO=0 (infinite).
    let (done_tx, done_rx) = mpsc::channel();
    let (port, server) = spawn_once(move |mut sock| {
        let _ = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n")
            .expect("write headers");
        sock.flush().ok();
        done_rx.recv_timeout(Duration::from_secs(5)).ok();
    });
    let client_sub_ms = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .timeout(None)
            .read_timeout(Some(Duration::from_nanos(1))),
    );
    let resp = client_sub_ms
        .send(&Request::get(format!("http://127.0.0.1:{port}/subms")))
        .expect("headers ok");
    let started = monotonic_now();
    let err = resp
        .read_to_end_limited(64)
        .expect_err("sub-ms read_timeout must not become infinite");
    assert!(err.is_timeout(), "expected timeout, got {err:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    done_tx.send(()).ok();
    server.join().expect("server thread");
}
