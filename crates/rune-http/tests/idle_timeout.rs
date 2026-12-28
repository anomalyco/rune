//! Per-read body idle timeout tests for `rune_http::BodyReader::set_read_timeout`.

use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rune_http::{Client, ClientConfig, ProxyConfig, Request};

#[allow(clippy::disallowed_methods)] // rune-http is a zero-dependency leaf crate
fn now() -> Instant {
    Instant::now()
}

fn read_request_head(stream: &mut std::net::TcpStream) {
    let mut buf = [0u8; 1024];
    let mut seen = Vec::new();
    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf).expect("read request head");
        if n == 0 {
            break;
        }
        seen.extend_from_slice(&buf[..n]);
    }
}

fn idle_client() -> Client {
    Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .connect_timeout(Some(Duration::from_secs(5)))
            .header_timeout(Some(Duration::from_secs(5)))
            .timeout(None),
    )
}

#[test]
fn fixed_and_chunked_body_idle_timeout_fires_on_silence() {
    for chunked in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            read_request_head(&mut sock);
            if chunked {
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\nping\r\n",
                )
                .unwrap();
            } else {
                sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\nConnection: close\r\n\r\nping",
                )
                .unwrap();
            }
            sock.flush().unwrap();
            stop_rx.recv_timeout(Duration::from_secs(5)).ok();
        });

        let resp = idle_client()
            .send(&Request::get(format!("http://{addr}/stall")))
            .unwrap();
        let mut body = resp.into_body();
        assert_eq!(
            body.set_read_timeout(Some(Duration::ZERO))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        body.set_read_timeout(Some(Duration::from_millis(120)))
            .unwrap();

        let started = now();
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        let err = loop {
            match body.read(&mut buf) {
                Ok(0) => panic!("expected timeout, got EOF (chunked={chunked})"),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) => break e,
            }
        };
        let elapsed = started.elapsed();
        stop_tx.send(()).ok();
        server.join().unwrap();

        assert_eq!(out, b"ping", "chunked={chunked}");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "chunked={chunked}");
        assert!(elapsed < Duration::from_secs(3), "elapsed={elapsed:?}");
    }
}

#[test]
fn body_idle_timeout_resets_when_bytes_arrive() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n")
            .unwrap();
        sock.flush().unwrap();
        for i in 0..8u8 {
            thread::sleep(Duration::from_millis(80));
            sock.write_all(&[b'a' + i]).unwrap();
            sock.flush().unwrap();
        }
    });

    let started = now();
    let resp = idle_client()
        .send(&Request::get(format!("http://{addr}/trickle")))
        .unwrap();
    let mut body = resp.into_body();
    // Total transfer is ~640ms, longer than the 450ms idle limit, while each gap is 80ms.
    body.set_read_timeout(Some(Duration::from_millis(450)))
        .unwrap();
    let mut out = Vec::new();
    body.read_to_end(&mut out).unwrap();
    let elapsed = started.elapsed();
    server.join().unwrap();

    assert_eq!(out, b"abcdefgh");
    assert!(elapsed >= Duration::from_millis(450), "elapsed={elapsed:?}");
}
