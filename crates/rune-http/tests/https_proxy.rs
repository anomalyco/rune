//! Integration tests for `https://` proxy TLS wrapping before `CONNECT` and HTTP forwarding.

#![forbid(unsafe_code)]

use std::io::ErrorKind;
use std::io::Write as _;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune_http::{
    BodyFraming, Client, ClientConfig, Error, IoStream, ProxyConfig, Result, TlsConnector,
    parse_response_head, read_head,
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
