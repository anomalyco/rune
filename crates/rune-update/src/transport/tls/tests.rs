//! Deterministic loopback runtime tests for [`super::NativeTlsConnector`] via [`UreqTransport`].

#![forbid(unsafe_code)]

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use std::io::{Read as _, Write as _};
#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use std::net::{Shutdown, TcpListener};
#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use std::sync::mpsc;
#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use std::thread;
#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use std::time::Duration;

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
use crate::transport::{HttpRequest, Transport as _, TransportError, UreqTransport};

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
#[test]
fn https_rejects_plain_http_peer_as_tls_error() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let port = listener.local_addr().expect("listener addr").port();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
            let mut record_header = [0u8; 5];
            if stream.read_exact(&mut record_header).is_ok() && record_header[0] == 0x16 {
                let body_len =
                    usize::from(u16::from_be_bytes([record_header[3], record_header[4]]));
                let mut client_hello = vec![0u8; body_len];
                stream.read_exact(&mut client_hello).ok();
            }
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nnot-tls",
                )
                .ok();
            stream.flush().ok();
            stream.shutdown(Shutdown::Write).ok();
            let _waited = release_rx.recv_timeout(Duration::from_secs(5));
        }
    });

    let transport = UreqTransport::new().with_timeout(Duration::from_secs(3));
    let err = transport
        .get(&HttpRequest {
            url: format!("https://127.0.0.1:{port}/plain"),
            headers: Vec::new(),
            timeout: Some(Duration::from_secs(3)),
        })
        .err()
        .expect("plain HTTP response on https:// must fail");
    let _sent = release_tx.send(());
    assert!(
        matches!(err, TransportError::Tls(_)),
        "expected TransportError::Tls for plain HTTP on https://, got {err:?}"
    );
    server.join().ok();
}

#[cfg(any(windows, target_os = "macos", all(unix, not(target_vendor = "apple"))))]
#[test]
fn https_stalled_handshake_returns_network_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stall listener");
    let port = listener.local_addr().expect("listener addr").port();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let server = thread::spawn(move || {
        if let Ok((_stream, _)) = listener.accept() {
            let _waited = release_rx.recv_timeout(Duration::from_secs(5));
        }
    });

    let transport = UreqTransport::new();
    let err = transport
        .get(&HttpRequest {
            url: format!("https://127.0.0.1:{port}/stall"),
            headers: Vec::new(),
            timeout: Some(Duration::from_millis(200)),
        })
        .err()
        .expect("stalled TLS handshake must time out");
    assert!(
        matches!(err, TransportError::Network(ref msg) if msg.to_ascii_lowercase().contains("timeout")),
        "expected TransportError::Network timeout, got {err:?}"
    );
    let _sent = release_tx.send(());
    server.join().ok();
}

#[cfg(windows)]
#[test]
fn windows_map_io_or_tls_preserves_raw_network_errors() {
    use std::io::{self, ErrorKind};

    use super::{is_tls_error, map_io_or_tls};

    let network_kinds = [
        ErrorKind::ConnectionRefused,
        ErrorKind::ConnectionReset,
        ErrorKind::ConnectionAborted,
        ErrorKind::NotConnected,
        ErrorKind::BrokenPipe,
        ErrorKind::TimedOut,
        ErrorKind::UnexpectedEof,
        ErrorKind::Interrupted,
        ErrorKind::WouldBlock,
        ErrorKind::AddrInUse,
        ErrorKind::AddrNotAvailable,
        ErrorKind::NetworkUnreachable,
        ErrorKind::HostUnreachable,
        ErrorKind::NetworkDown,
    ];
    for kind in network_kinds {
        let mapped = map_io_or_tls(io::Error::new(kind, "drop"), "TLS handshake failed");
        assert!(
            !is_tls_error(&mapped),
            "raw socket {kind:?} must stay a network error, got {mapped:?}"
        );
    }

    let timed_out = io::Error::new(ErrorKind::TimedOut, "request read timeout");
    let mapped_timeout = map_io_or_tls(timed_out, "TLS handshake failed");
    assert!(matches!(mapped_timeout, rune_http::Error::Timeout(_)));
    assert!(!is_tls_error(&mapped_timeout));

    // SEC_E_INVALID_TOKEN (0x80090308), CERT_E_UNTRUSTEDROOT (0x800B0109), and generic TLS errors.
    for raw_code in [-2_146_893_048i32, -2_146_762_487i32] {
        let mapped = map_io_or_tls(
            io::Error::from_raw_os_error(raw_code),
            "TLS handshake failed",
        );
        assert!(
            is_tls_error(&mapped),
            "Schannel HRESULT {raw_code:#x} must map to TLS error, got {mapped:?}"
        );
    }
    let other = map_io_or_tls(io::Error::other("bad cert"), "TLS handshake failed");
    assert!(is_tls_error(&other));
}

#[cfg(windows)]
#[test]
fn windows_streaming_eof_without_close_notify_returns_unexpected_eof() {
    use std::io::ErrorKind;

    use super::{map_stream_io_err, windows::on_streaming_eof};

    let boundary = on_streaming_eof(true)
        .expect_err("TCP EOF at a TLS record boundary without close_notify must fail");
    assert_eq!(boundary.kind(), ErrorKind::UnexpectedEof);
    assert!(boundary.to_string().contains("close_notify"));
    let mapped_boundary = map_stream_io_err(boundary, "TLS read failed");
    assert_eq!(mapped_boundary.kind(), ErrorKind::UnexpectedEof);

    let mid_record = on_streaming_eof(false).expect_err("TCP EOF inside a TLS record must fail");
    assert_eq!(mid_record.kind(), ErrorKind::UnexpectedEof);
    let mapped_mid = map_stream_io_err(mid_record, "TLS read failed");
    assert_eq!(mapped_mid.kind(), ErrorKind::UnexpectedEof);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_read_close_requires_graceful_close_notify() {
    use std::io::{self, ErrorKind};

    use super::macos::{
        errSSLClosedAbort, errSSLClosedGraceful, errSSLClosedNoNotify, errSSLPeerAuthCompleted,
        errSecIO, map_read_close_status, translate_err,
    };
    use super::map_stream_io_err;

    assert_eq!(
        map_read_close_status(errSSLClosedGraceful, || None)
            .expect("graceful close handled")
            .expect("authenticated close_notify maps to clean EOF"),
        0
    );

    let graceful_with_err = map_read_close_status(errSSLClosedGraceful, || {
        Some(io::Error::new(ErrorKind::ConnectionReset, "reset"))
    })
    .expect("graceful close handled")
    .expect_err("captured transport error must not become clean EOF");
    assert_eq!(graceful_with_err.kind(), ErrorKind::ConnectionReset);

    for status in [errSSLClosedNoNotify, errSSLClosedAbort] {
        let err = map_read_close_status(status, || None)
            .expect("unauthenticated close handled")
            .expect_err("unauthenticated close without close_notify must fail");
        assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
        assert!(err.to_string().contains("close_notify"));
        let mapped = map_stream_io_err(err, "TLS read failed");
        assert_eq!(mapped.kind(), ErrorKind::UnexpectedEof);
    }

    let abort_with_reset = map_read_close_status(errSSLClosedAbort, || {
        Some(io::Error::new(ErrorKind::ConnectionReset, "peer reset"))
    })
    .expect("abort close handled")
    .expect_err("abort with captured reset must return reset");
    assert_eq!(abort_with_reset.kind(), ErrorKind::ConnectionReset);

    for status in [errSecIO, errSSLPeerAuthCompleted] {
        assert!(
            map_read_close_status(status, || panic!("non-close status must not take conn.err"))
                .is_none()
        );
    }

    assert_eq!(
        translate_err(&io::Error::new(ErrorKind::NotFound, "not found")),
        errSecIO
    );
    assert_eq!(
        translate_err(&io::Error::new(ErrorKind::ConnectionReset, "reset")),
        errSSLClosedAbort
    );
}
