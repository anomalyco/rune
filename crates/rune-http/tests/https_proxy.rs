//! Integration tests for `https://` proxy TLS wrapping before `CONNECT` and HTTP forwarding.

#![forbid(unsafe_code)]

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune_http::{
    BodyFraming, Client, ClientConfig, Error, IoStream, ProxyConfig, Request, Result,
    TlsConnector, parse_response_head, read_head,
};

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

struct RecordingTls {
    hosts: Arc<Mutex<Vec<String>>>,
}

impl TlsConnector for RecordingTls {
    fn connect(&self, host: &str, stream: Box<dyn IoStream>) -> Result<Box<dyn IoStream>> {
        self.hosts.lock().expect("lock hosts").push(host.to_owned());
        Ok(stream)
    }
}

#[test]
fn https_proxy_requires_tls_connector_before_dialing() {
    let decoy = TcpListener::bind("127.0.0.1:0").expect("bind decoy");
    let port = decoy.local_addr().expect("decoy addr").port();
    decoy.set_nonblocking(true).ok();

    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!("https://127.0.0.1:{port}")))
            .timeout(Some(Duration::from_secs(5))),
    );
    let err = client
        .get("http://origin.example/item")
        .expect_err("https:// proxy without TlsConnector must fail");
    assert!(matches!(err, Error::Tls(_)), "got: {err:?}");
    assert_eq!(decoy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn https_proxy_wraps_proxy_tls_before_connect_and_origin_tls() {
    let (proxy_port, proxy_srv) = spawn_once(|mut sock| {
        let connect_req = read_request_head(&mut sock);
        assert!(connect_req.starts_with("CONNECT target.example:8443 HTTP/1.1\r\n"));
        assert!(connect_req.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .ok();
        let inner_req = read_request_head(&mut sock);
        assert!(inner_req.starts_with("GET /release.json HTTP/1.1\r\n"));
        assert!(!inner_req.contains("Proxy-Authorization"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .ok();
    });

    let hosts = Arc::new(Mutex::new(Vec::new()));
    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!(
                "https://user:pass@127.0.0.1:{proxy_port}"
            )))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::clone(&hosts),
    }));

    let resp = client
        .get("https://target.example:8443/release.json")
        .expect("double-TLS CONNECT response");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(16).expect("body"), b"ok");
    assert_eq!(
        *hosts.lock().expect("lock"),
        ["127.0.0.1", "target.example"]
    );
    proxy_srv.join().expect("join");
}

#[test]
fn https_proxy_wraps_proxy_tls_for_plain_http_target() {
    let (proxy_port, proxy_srv) = spawn_once(|mut sock| {
        let req = read_request_head(&mut sock);
        assert!(req.starts_with("GET http://origin.example/item HTTP/1.1\r\n"));
        assert!(req.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nplain")
            .ok();
    });

    let hosts = Arc::new(Mutex::new(Vec::new()));
    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!(
                "https://user:pass@127.0.0.1:{proxy_port}"
            )))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::clone(&hosts),
    }));

    let resp = client
        .get("http://origin.example/item")
        .expect("plain HTTP over HTTPS proxy");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(16).expect("body"), b"plain");
    assert_eq!(*hosts.lock().expect("lock"), ["127.0.0.1"]);
    proxy_srv.join().expect("join");
}

#[test]
fn connect_2xx_ignores_framing_headers_and_parser_handles_obs_text_and_304_te() {
    // RFC 9110 section 9.3.6: 2xx CONNECT responses ignore Transfer-Encoding and Content-Length.
    let (proxy_port, proxy_srv) = spawn_once(|mut sock| {
        let connect_req = read_request_head(&mut sock);
        assert!(connect_req.starts_with("CONNECT target.example:8443 HTTP/1.1\r\n"));
        assert!(connect_req.contains("Proxy-Authorization: Basic Y29ycFxhbGljZTpwQHNz\r\n"));
        sock.write_all(
            b"HTTP/1.0 200 Connection Established\r\nTransfer-Encoding: gzip, chunked\r\nContent-Length: 10\r\n\r\n",
        )
        .ok();
        let inner_req = read_request_head(&mut sock);
        assert!(inner_req.starts_with("GET /tunnel HTTP/1.1\r\n"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .ok();
    });

    let hosts = Arc::new(Mutex::new(Vec::new()));
    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!(
                "http://corp%5Calice:p%40ss@127.0.0.1:{proxy_port}"
            )))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::clone(&hosts),
    }));

    let resp = client
        .get("https://target.example:8443/tunnel")
        .expect("CONNECT 200 with framing headers must succeed");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(16).expect("body"), b"ok");
    assert_eq!(*hosts.lock().expect("lock"), ["target.example"]);
    proxy_srv.join().expect("join");

    // Non-2xx CONNECT responses still enforce strict framing validation.
    let (bad_port, bad_srv) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(
            b"HTTP/1.1 407 Proxy Auth Required\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n",
        )
        .ok();
    });
    let bad_client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!("http://127.0.0.1:{bad_port}")))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::new(Mutex::new(Vec::new())),
    }));
    let err = bad_client
        .get("https://target.example:8443/rejected")
        .expect_err("non-2xx CONNECT with dual TE+CL must fail");
    assert!(
        matches!(&err, Error::ProxyFailed(msg) if msg.contains("invalid CONNECT response")),
        "got: {err:?}"
    );
    bad_srv.join().expect("join");

    // Bodyless 1xx/204/304 responses accept Transfer-Encoding (even non-chunked) as None, while
    // dual Transfer-Encoding + Content-Length remains rejected on non-CONNECT responses.
    for raw in [
        &b"HTTP/1.1 103 Early Hints\r\nTransfer-Encoding: chunked\r\n\r\n"[..],
        &b"HTTP/1.1 204 No Content\r\nTransfer-Encoding: gzip\r\n\r\n"[..],
        &b"HTTP/1.1 304 Not Modified\r\nTransfer-Encoding: gzip, chunked\r\n\r\n"[..],
    ] {
        let head = parse_response_head(raw, 16).expect("bodyless response with TE");
        assert_eq!(head.framing, BodyFraming::None);
    }
    for raw in [
        &b"HTTP/1.1 304 Not Modified\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n"[..],
        &b"HTTP/1.1 204 No Content\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n"[..],
    ] {
        let err = parse_response_head(raw, 16).expect_err("dual TE+CL must fail");
        assert!(matches!(err, Error::InvalidResponse(_)), "got: {err:?}");
    }

    // Valid UTF-8 stays UTF-8; invalid UTF-8 obs-text widens as ISO-8859-1 in reason and values.
    let obs = parse_response_head(
        b"HTTP/1.1 200 Caf\xe9\r\nX-Latin1: resum\xe9\xff\r\nX-Utf8: caf\xc3\xa9\r\n\r\n",
        16,
    )
    .expect("obs-text response head");
    assert_eq!(obs.reason, "Caf\u{00e9}");
    assert_eq!(obs.headers.get("x-latin1"), Some("resum\u{00e9}\u{00ff}"));
    assert_eq!(obs.headers.get("x-utf8"), Some("caf\u{00e9}"));

    // Control bytes remain rejected in both reason phrases and header values.
    for raw in [
        &b"HTTP/1.1 200 O\x07K\r\n\r\n"[..],
        &b"HTTP/1.1 200 O\x7fK\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nX-Bad: a\x00b\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nX-Bad: a\x1fb\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nX-Bad: a\x7fb\r\n\r\n"[..],
    ] {
        let err = parse_response_head(raw, 16).expect_err("control byte must fail");
        assert!(matches!(err, Error::InvalidResponse(_)), "got: {err:?}");
    }
}

#[test]
fn proxy_authorization_isolation_connect_forwarding_and_limits() {
    // Duplicate Proxy-Authorization (case-insensitive) is rejected before dialing.
    let decoy = TcpListener::bind("127.0.0.1:0").expect("bind decoy");
    let decoy_port = decoy.local_addr().expect("decoy addr").port();
    decoy.set_nonblocking(true).ok();
    let dup = Request::get(format!("http://127.0.0.1:{decoy_port}/"))
        .header("Proxy-Authorization", "Basic YQ==")
        .header("proxy-authorization", "Basic Yg==");
    let err = Client::with_config(ClientConfig::new().proxy(ProxyConfig::None))
        .send(&dup)
        .expect_err("duplicate Proxy-Authorization must fail");
    assert!(
        matches!(&err, Error::InvalidHeader(msg) if msg == "duplicate Proxy-Authorization header in request"),
        "got: {err:?}"
    );
    assert_eq!(decoy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

    // Direct request strips caller Proxy-Authorization and decrements total_headers (fits in 2).
    let (direct_port, direct_srv) = spawn_once(|mut sock| {
        let req = read_request_head(&mut sock);
        assert!(!req.to_ascii_lowercase().contains("proxy-authorization"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .ok();
    });
    let resp = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .max_headers(2)
            .timeout(Some(Duration::from_secs(5))),
    )
    .send(
        &Request::get(format!("http://127.0.0.1:{direct_port}/direct"))
            .header("Host", format!("127.0.0.1:{direct_port}"))
            .header("Connection", "close")
            .header("Proxy-Authorization", "Basic c2VjcmV0"),
    )
    .expect("direct request with stripped Proxy-Authorization");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(16).expect("body"), b"ok");
    direct_srv.join().expect("join");

    // The same 3 explicit headers fail when max_headers=1, when no Proxy-Authorization is present,
    // or when forwarded over a plain-HTTP proxy that retains Proxy-Authorization.
    let err = Client::with_config(ClientConfig::new().proxy(ProxyConfig::None).max_headers(1))
        .send(
            &Request::get(format!("http://127.0.0.1:{decoy_port}/direct"))
                .header("Host", format!("127.0.0.1:{decoy_port}"))
                .header("Connection", "close")
                .header("Proxy-Authorization", "Basic c2VjcmV0"),
        )
        .expect_err("Host + Connection with stripped Proxy-Authorization must exceed max_headers=1");
    assert!(
        matches!(err, Error::TooManyHeaders { max: 1, .. }),
        "got: {err:?}"
    );
    let err = Client::with_config(ClientConfig::new().proxy(ProxyConfig::None).max_headers(2))
        .send(
            &Request::get(format!("http://127.0.0.1:{decoy_port}/direct"))
                .header("Host", format!("127.0.0.1:{decoy_port}"))
                .header("Connection", "close")
                .header("X-Extra", "1"),
        )
        .expect_err("3 non-stripped headers must exceed max_headers=2");
    assert!(
        matches!(err, Error::TooManyHeaders { count: 3, max: 2 }),
        "got: {err:?}"
    );
    let err = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!("http://127.0.0.1:{decoy_port}")))
            .max_headers(2),
    )
    .send(
        &Request::get("http://origin.example/item")
            .header("Host", "origin.example")
            .header("Connection", "close")
            .header("Proxy-Authorization", "Basic c2VjcmV0"),
    )
    .expect_err("plain-HTTP proxy retains Proxy-Authorization and must exceed max_headers=2");
    assert!(
        matches!(err, Error::TooManyHeaders { count: 3, max: 2 }),
        "got: {err:?}"
    );
    assert_eq!(decoy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

    // NO_PROXY bypass also strips caller Proxy-Authorization from the direct origin request.
    let (bypass_port, bypass_srv) = spawn_once(|mut sock| {
        let req = read_request_head(&mut sock);
        assert!(!req.to_ascii_lowercase().contains("proxy-authorization"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .ok();
    });
    let resp = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url_with_no_proxy(
                format!("http://user:pass@127.0.0.1:{decoy_port}"),
                "127.0.0.1",
            ))
            .timeout(Some(Duration::from_secs(5))),
    )
    .send(
        &Request::get(format!("http://127.0.0.1:{bypass_port}/bypass"))
            .header("pRoXy-AuThOrIzAtIoN", "Bearer bypassed"),
    )
    .expect("bypassed request with stripped Proxy-Authorization");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(16).expect("body"), b"ok");
    bypass_srv.join().expect("join");
    assert_eq!(decoy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);

    // HTTPS CONNECT forwards caller Proxy-Authorization (overriding proxy URL auth) and omits it
    // from the tunneled origin request, fitting within max_headers=2 for both heads.
    let (connect_port, connect_srv) = spawn_once(|mut sock| {
        let connect_req = read_request_head(&mut sock);
        assert!(connect_req.starts_with("CONNECT target.example:443 HTTP/1.1\r\n"));
        assert!(connect_req.contains("Proxy-Authorization: Bearer req-tok\r\n"));
        assert!(!connect_req.contains("dXNlcjpwYXNz"));
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .ok();
        let inner_req = read_request_head(&mut sock);
        assert!(inner_req.starts_with("GET /secret HTTP/1.1\r\n"));
        assert!(!inner_req.to_ascii_lowercase().contains("proxy-authorization"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .ok();
    });
    let resp = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!(
                "http://user:pass@127.0.0.1:{connect_port}"
            )))
            .max_headers(2)
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::new(Mutex::new(Vec::new())),
    }))
    .send(
        &Request::get("https://target.example/secret")
            .header("proxy-authorization", "Bearer req-tok"),
    )
    .expect("CONNECT request with caller Proxy-Authorization");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(16).expect("body"), b"ok");
    connect_srv.join().expect("join");

    // Plain HTTP absolute-form proxy preserves caller Proxy-Authorization over proxy URL auth.
    let (plain_port, plain_srv) = spawn_once(|mut sock| {
        let req = read_request_head(&mut sock);
        assert!(req.starts_with("GET http://origin.example/item HTTP/1.1\r\n"));
        assert!(req.contains("pRoXy-AuThOrIzAtIoN: Bearer req-tok\r\n"));
        assert!(!req.contains("dXNlcjpwYXNz"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .ok();
    });
    let resp = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!(
                "http://user:pass@127.0.0.1:{plain_port}"
            )))
            .timeout(Some(Duration::from_secs(5))),
    )
    .send(
        &Request::get("http://origin.example/item")
            .header("pRoXy-AuThOrIzAtIoN", "Bearer req-tok"),
    )
    .expect("plain HTTP proxy request with caller Proxy-Authorization");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(16).expect("body"), b"ok");
    plain_srv.join().expect("join");

    // CONNECT head exceeding max_header_bytes fails before writing to the proxy socket.
    let (big_port, big_srv) = spawn_once(|mut sock| {
        let mut buf = [0u8; 16];
        match sock.read(&mut buf) {
            Ok(0) => {}
            Err(err) if err.kind() == ErrorKind::ConnectionReset => {}
            other => panic!("expected zero CONNECT bytes written, got: {other:?}"),
        }
    });
    let err = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!("http://127.0.0.1:{big_port}")))
            .max_header_bytes(64)
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::new(Mutex::new(Vec::new())),
    }))
    .send(
        &Request::get("https://a/")
            .header("Proxy-Authorization", format!("Basic {}", "A".repeat(48))),
    )
    .expect_err("oversized CONNECT request head must fail");
    assert!(
        matches!(err, Error::HeaderTooLarge { size, max: 64 } if size > 64),
        "got: {err:?}"
    );
    big_srv.join().expect("join");
}

#[test]
fn transfer_encoding_ignores_empty_list_elements_and_rejects_empty_values() {
    for raw in [
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: , chunked\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, \r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: , , CHUNKED , ,\r\n\r\n"[..],
    ] {
        let head = parse_response_head(raw, 16).expect("empty TE list elements");
        assert_eq!(head.framing, BodyFraming::Chunked);
    }

    for raw in [
        &b"HTTP/1.1 204 No Content\r\nTransfer-Encoding: , chunked\r\n\r\n"[..],
        &b"HTTP/1.1 304 Not Modified\r\nTransfer-Encoding: gzip, , chunked\r\n\r\n"[..],
    ] {
        let head = parse_response_head(raw, 16).expect("bodyless TE with empty elements");
        assert_eq!(head.framing, BodyFraming::None);
    }

    for status in ["200 OK", "204 No Content", "304 Not Modified"] {
        for value in ["", "   ", ", ", ",,,"] {
            let raw = format!("HTTP/1.1 {status}\r\nTransfer-Encoding: {value}\r\n\r\n");
            let err = parse_response_head(raw.as_bytes(), 16).expect_err(&raw);
            assert!(matches!(err, Error::InvalidResponse(_)), "{raw:?}: {err:?}");
        }
    }

    for raw in [
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, , chunked\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, , chunked\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: , chunked\r\nContent-Length: 5\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: \r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: , bad token\r\n\r\n"[..],
    ] {
        let err = parse_response_head(raw, 16).expect_err("invalid TE must fail");
        assert!(matches!(err, Error::InvalidResponse(_)), "got: {err:?}");
    }
}
