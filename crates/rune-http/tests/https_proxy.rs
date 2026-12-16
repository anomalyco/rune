//! Integration tests for `https://` proxy TLS wrapping before `CONNECT` and HTTP forwarding.

#![forbid(unsafe_code)]

use std::io::ErrorKind;
use std::io::Write as _;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune_http::{Client, ClientConfig, Error, IoStream, ProxyConfig, Result, TlsConnector, read_head};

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
