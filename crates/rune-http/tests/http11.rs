//! Loopback HTTP/1.1 integration and protocol-safety tests for `rune-http`.

#![forbid(unsafe_code)]

use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use rune_http::{
    BodyFraming, ChunkedReader, Client, ClientConfig, Error, Headers, IoStream, ProxyConfig,
    Request, Result,
    TlsConnector, Url, matches_no_proxy, parse_response_head, read_head,
};

fn direct_client() -> Client {
    Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .connect_timeout(Some(Duration::from_secs(5)))
            .header_timeout(Some(Duration::from_secs(5)))
            .timeout(Some(Duration::from_secs(5))),
    )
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

struct RecordingTls {
    hosts: Arc<Mutex<Vec<String>>>,
}

impl TlsConnector for RecordingTls {
    fn connect(&self, host: &str, stream: Box<dyn IoStream>) -> Result<Box<dyn IoStream>> {
        self.hosts.lock().expect("lock hosts").push(host.to_owned());
        Ok(stream)
    }
}

struct StallingTls;

impl TlsConnector for StallingTls {
    fn connect(&self, _host: &str, mut stream: Box<dyn IoStream>) -> Result<Box<dyn IoStream>> {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte)?;
        Ok(stream)
    }
}

#[test]
fn get_200_ok_headers_and_body() {
    let (port, server) = spawn_once(|mut sock| {
        let req = read_request_head(&mut sock);
        assert!(req.starts_with("GET /releases/latest.json?v=1 HTTP/1.1\r\n"));
        assert!(req.contains("Connection: close\r\n"));
        assert!(req.contains("User-Agent: rune-http-test/1\r\n"));
        assert!(req.contains("If-None-Match: \"abc\"\r\n"));
        sock.write_all(
            b"HTTP/1.1 200 OK\r\nETag: \"abc\"\r\nX-Multi: one\r\nX-Multi: two\r\nContent-Length: 11\r\n\r\nhello world",
        )
        .ok();
    });

    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .user_agent("rune-http-test/1")
            .timeout(Some(Duration::from_secs(5))),
    );
    let resp = client
        .send(
            &Request::get(format!("http://127.0.0.1:{port}/releases/latest.json?v=1#frag"))
                .header("If-None-Match", "\"abc\""),
        )
        .expect("200 response");

    assert_eq!(resp.status(), 200);
    assert_eq!(resp.reason(), "OK");
    assert_eq!(resp.content_length(), Some(11));
    assert_eq!(resp.header("etag"), Some("\"abc\""));
    assert_eq!(resp.header("ETAG"), Some("\"abc\""));
    let multi: Vec<&str> = resp.headers().get_all("x-multi").collect();
    assert_eq!(multi, ["one", "two"]);
    let body = resp.read_to_end_limited(64).expect("read body");
    assert_eq!(body, b"hello world");
    server.join().expect("join");
}

#[test]
fn get_206_partial_content_with_range_header() {
    let (port, server) = spawn_once(|mut sock| {
        let req = read_request_head(&mut sock);
        assert!(req.contains("Range: bytes=2-5\r\n"), "got: {req}");
        sock.write_all(
            b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-5/10\r\nContent-Length: 4\r\n\r\n2345",
        )
        .ok();
    });

    let resp = direct_client()
        .send(&Request::get(format!("http://127.0.0.1:{port}/blob")).range(2, 5))
        .expect("206 response");

    assert_eq!(resp.status(), 206);
    assert_eq!(resp.reason(), "Partial Content");
    assert_eq!(resp.header("content-range"), Some("bytes 2-5/10"));
    assert_eq!(resp.content_length(), Some(4));
    let body = resp.read_to_end_limited(16).expect("read range body");
    assert_eq!(body, b"2345");
    server.join().expect("join");
}

#[test]
fn status_302_is_not_auto_followed() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);

    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept");
        hits_srv.fetch_add(1, Ordering::SeqCst);
        sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let _req = read_request_head(&mut sock);
        let resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/next\r\nContent-Length: 5\r\n\r\nmoved"
        );
        sock.write_all(resp.as_bytes()).ok();
        listener.set_nonblocking(true).ok();
        thread::sleep(Duration::from_millis(50));
        if listener.accept().is_ok() {
            hits_srv.fetch_add(1, Ordering::SeqCst);
        }
    });

    let resp = direct_client()
        .get(format!("http://127.0.0.1:{port}/start"))
        .expect("302 response");
    assert_eq!(resp.status(), 302);
    assert_eq!(
        resp.header("location"),
        Some(format!("http://127.0.0.1:{port}/next").as_str())
    );
    server.join().expect("join");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn status_404_returned_as_ok_with_body() {
    let (port, server) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\n\r\nmissing")
            .ok();
    });

    let resp = direct_client()
        .get(format!("http://127.0.0.1:{port}/nope"))
        .expect("404 returned as Ok");
    assert_eq!(resp.status(), 404);
    assert_eq!(resp.reason(), "Not Found");
    assert_eq!(resp.read_to_end_limited(32).expect("body"), b"missing");
    server.join().expect("join");
}

#[test]
fn head_and_304_and_interim_103_and_post_body() {
    let (head_port, head_srv) = spawn_once(|mut sock| {
        let req = read_request_head(&mut sock);
        assert!(req.starts_with("HEAD /file HTTP/1.1\r\n"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9999\r\n\r\n")
            .ok();
    });
    let resp = direct_client()
        .send(&Request::head(format!("http://127.0.0.1:{head_port}/file")))
        .expect("HEAD");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.content_length(), Some(9999));
    assert!(resp.read_to_end_limited(16).expect("empty HEAD").is_empty());
    head_srv.join().expect("join");

    let (nm_port, nm_srv) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(
            b"HTTP/1.1 103 Early Hints\r\nLink: </a.js>\r\n\r\nHTTP/1.1 304 Not Modified\r\nETag: \"v2\"\r\nContent-Length: 500\r\n\r\n",
        )
        .ok();
    });
    let resp = direct_client()
        .get(format!("http://127.0.0.1:{nm_port}/manifest"))
        .expect("304");
    assert_eq!(resp.status(), 304);
    assert_eq!(resp.header("etag"), Some("\"v2\""));
    assert!(resp.read_to_end_limited(16).expect("empty 304").is_empty());
    nm_srv.join().expect("join");

    let (post_port, post_srv) = spawn_once(|mut sock| {
        let mut seed = Vec::new();
        let raw = read_head(&mut sock, &mut seed, 64 * 1024).expect("post head");
        let head = String::from_utf8(raw).expect("utf8");
        assert!(head.starts_with("POST /submit HTTP/1.1\r\n"));
        assert!(head.contains("Content-Length: 4\r\n"));
        while seed.len() < 4 {
            let mut b = [0u8; 4];
            let n = sock.read(&mut b).expect("post body");
            assert!(n > 0);
            seed.extend_from_slice(&b[..n]);
        }
        assert_eq!(seed, b"ping");
        sock.write_all(b"HTTP/1.0 200 OK\r\n\r\npong").ok();
    });
    let resp = direct_client()
        .send(&Request::post(format!("http://127.0.0.1:{post_port}/submit")).body(b"ping".to_vec()))
        .expect("POST");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.content_length(), None);
    assert_eq!(resp.read_to_end_limited(16).expect("pong"), b"pong");
    post_srv.join().expect("join");
}

#[test]
fn chunked_with_extensions_trailers_and_fragmented_writes() {
    let (port, server) = spawn_once(|mut sock| {
        sock.set_nodelay(true).ok();
        let _req = read_request_head(&mut sock);
        let wire = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Transfer-Encoding: CHUNKED\r\n",
            "\r\n",
            "5;ext=alpha;flag\r\n",
            "hello\r\n",
            "0006 ;beta=\"1\"\r\n",
            " world\r\n",
            "1\r\n",
            "!\r\n",
            "0;last=yes\r\n",
            "X-Digest: sha256=deadbeef\r\n",
            "X-Trailer: ignored\r\n",
            "\r\n",
        );
        for (idx, chunk) in wire.as_bytes().chunks(1).enumerate() {
            if sock.write_all(chunk).is_err() {
                return;
            }
            sock.flush().ok();
            if idx == 45 || idx == 60 || idx == 78 || idx == 95 {
                thread::sleep(Duration::from_millis(1));
            }
        }
    });

    let resp = direct_client()
        .get(format!("http://127.0.0.1:{port}/stream"))
        .expect("chunked response");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.content_length(), None);
    let body = resp.read_to_end_limited(64).expect("chunked body");
    assert_eq!(body, b"hello world!");
    server.join().expect("join");
}

struct FlakyReader<'a> {
    data: &'a [u8],
    pos: usize,
    step: usize,
    would_blocks: usize,
    interrupts: usize,
}

impl Read for FlakyReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let phase = self.step % 3;
        self.step += 1;
        match phase {
            0 => {
                self.would_blocks += 1;
                Err(io::Error::new(ErrorKind::WouldBlock, "would block"))
            }
            1 => {
                self.interrupts += 1;
                Err(io::Error::new(ErrorKind::Interrupted, "interrupted"))
            }
            _ => {
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                buf[0] = self.data[self.pos];
                self.pos += 1;
                Ok(1)
            }
        }
    }
}

#[test]
fn chunked_reader_preserves_would_block_and_interrupted_and_enforces_limits() {
    let wire = b"5;ext=1\r\nhello\r\n7\r\n world!\r\n0\r\nX-Check: ok\r\n\r\n";
    let flaky = FlakyReader {
        data: wire,
        pos: 0,
        step: 0,
        would_blocks: 0,
        interrupts: 0,
    };
    let mut reader = ChunkedReader::new(flaky);
    let mut out = Vec::new();
    let mut tmp = [0u8; 2];
    let mut seen_wb = 0usize;
    let mut seen_intr = 0usize;

    loop {
        match reader.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&tmp[..n]),
            Err(err) if err.kind() == ErrorKind::WouldBlock => seen_wb += 1,
            Err(err) if err.kind() == ErrorKind::Interrupted => seen_intr += 1,
            Err(err) => panic!("unexpected error: {err}"),
        }
    }
    assert!(reader.is_done());
    assert_eq!(out, b"hello world!");
    let inner = reader.into_inner();
    assert_eq!(seen_wb, inner.would_blocks);
    assert_eq!(seen_intr, inner.interrupts);
    assert!(seen_wb > 10 && seen_intr > 10);

    let mut oversized_line = ChunkedReader::with_limits(&b"5;extension=toolong\r\nhello\r\n0\r\n\r\n"[..], 8, 64);
    let mut sink = Vec::new();
    assert_eq!(
        oversized_line.read_to_end(&mut sink).unwrap_err().kind(),
        ErrorKind::InvalidData
    );

    let mut oversized_trailer = ChunkedReader::with_limits(&b"0\r\nX-Long: 1234567890\r\n\r\n"[..], 64, 12);
    sink.clear();
    assert_eq!(
        oversized_trailer.read_to_end(&mut sink).unwrap_err().kind(),
        ErrorKind::InvalidData
    );

    let mut overflow = ChunkedReader::new(&b"10000000000000000\r\n"[..]);
    sink.clear();
    assert_eq!(
        overflow.read_to_end(&mut sink).unwrap_err().kind(),
        ErrorKind::InvalidData
    );

    let mut truncated = ChunkedReader::new(&b"5\r\nhel"[..]);
    sink.clear();
    assert_eq!(
        truncated.read_to_end(&mut sink).unwrap_err().kind(),
        ErrorKind::UnexpectedEof
    );

    let mut bare_lf = ChunkedReader::new(&b"5\nhello\n0\n\n"[..]);
    sink.clear();
    assert_eq!(
        bare_lf.read_to_end(&mut sink).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}

#[test]
fn connect_proxy_handshake_tls_upgrade_auth_and_ipv6() {
    let (proxy_port, proxy_srv) = spawn_once(|mut sock| {
        let connect_req = read_request_head(&mut sock);
        assert!(
            connect_req.starts_with("CONNECT target.example:8443 HTTP/1.1\r\n"),
            "got: {connect_req}"
        );
        assert!(connect_req.contains("Host: target.example:8443\r\n"));
        assert!(connect_req.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .ok();

        let inner_req = read_request_head(&mut sock);
        assert!(inner_req.starts_with("GET /secret HTTP/1.1\r\n"));
        assert!(inner_req.contains("Host: target.example:8443\r\n"));
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\ntunneled")
            .ok();
    });

    let hosts = Arc::new(Mutex::new(Vec::new()));
    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!(
                "http://user:pass@127.0.0.1:{proxy_port}"
            )))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::clone(&hosts),
    }));

    let resp = client
        .get("https://target.example:8443/secret")
        .expect("CONNECT tunnel response");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(32).expect("body"), b"tunneled");
    assert_eq!(*hosts.lock().expect("lock"), ["target.example"]);
    proxy_srv.join().expect("join");

    // IPv6 literal through CONNECT must keep brackets on the wire and pass bare `::1` to TLS.
    let (v6_port, v6_srv) = spawn_once(|mut sock| {
        let connect_req = read_request_head(&mut sock);
        assert!(connect_req.starts_with("CONNECT [::1]:8443 HTTP/1.1\r\n"));
        sock.write_all(b"HTTP/1.0 200 Connection established\r\n\r\n")
            .ok();
        let inner_req = read_request_head(&mut sock);
        assert!(inner_req.contains("Host: [::1]:8443\r\n"));
        sock.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").ok();
    });
    let v6_hosts = Arc::new(Mutex::new(Vec::new()));
    let v6_client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!("http://127.0.0.1:{v6_port}")))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::clone(&v6_hosts),
    }));
    let resp = v6_client
        .get("https://[::1]:8443/v6")
        .expect("IPv6 CONNECT");
    assert_eq!(resp.status(), 204);
    assert_eq!(*v6_hosts.lock().expect("lock"), ["::1"]);
    v6_srv.join().expect("join");
}

#[test]
fn connect_proxy_rejection_and_http_proxy_and_no_proxy() {
    let (rej_port, rej_srv) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
            .ok();
    });
    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!("http://127.0.0.1:{rej_port}")))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::new(Mutex::new(Vec::new())),
    }));
    let err = client
        .get("https://blocked.example/path")
        .expect_err("407 must fail");
    assert!(matches!(err, Error::ProxyFailed(_)), "got: {err:?}");
    rej_srv.join().expect("join");

    // Plain HTTP request forwarded in absolute-form through proxy.
    let (http_proxy_port, http_proxy_srv) = spawn_once(|mut sock| {
        let req = read_request_head(&mut sock);
        assert!(
            req.starts_with("GET http://origin.example/item HTTP/1.1\r\n"),
            "got: {req}"
        );
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .ok();
    });
    let http_proxy_client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!(
                "http://127.0.0.1:{http_proxy_port}"
            )))
            .timeout(Some(Duration::from_secs(5))),
    );
    let resp = http_proxy_client
        .get("http://origin.example/item")
        .expect("plain HTTP proxy");
    assert_eq!(resp.read_to_end_limited(16).expect("ok"), b"ok");
    http_proxy_srv.join().expect("join");

    // NO_PROXY bypasses decoy proxy and hits origin directly.
    let decoy = TcpListener::bind("127.0.0.1:0").expect("bind decoy");
    let decoy_port = decoy.local_addr().expect("decoy addr").port();
    decoy.set_nonblocking(true).ok();
    let (origin_port, origin_srv) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\ndirect")
            .ok();
    });
    let bypass_client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url_with_no_proxy(
                format!("http://127.0.0.1:{decoy_port}"),
                "example.com, 127.0.0.1",
            ))
            .timeout(Some(Duration::from_secs(5))),
    );
    let resp = bypass_client
        .get(format!("http://127.0.0.1:{origin_port}/direct"))
        .expect("bypassed proxy");
    assert_eq!(resp.read_to_end_limited(16).expect("direct"), b"direct");
    assert_eq!(decoy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    origin_srv.join().expect("join");

    assert!(matches_no_proxy("*", "anything.example", 443));
    assert!(matches_no_proxy("example.com", "example.com", 443));
    assert!(matches_no_proxy("example.com", "sub.example.com", 443));
    assert!(matches_no_proxy(".example.com", "sub.example.com", 443));
    assert!(!matches_no_proxy("example.com", "notexample.com", 443));
    assert!(matches_no_proxy("example.com:8080", "sub.example.com", 8080));
    assert!(!matches_no_proxy("example.com:8080", "sub.example.com", 443));
    assert!(!matches_no_proxy("0.0.1", "127.0.0.1", 80));
    assert!(matches_no_proxy("[::1]:8443", "::1", 8443));
    assert!(matches_no_proxy("0:0:0:0:0:0:0:1", "::1", 443));
}

#[test]
fn oversized_header_and_too_many_headers_rejected() {
    let (port, server) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        let big = "a".repeat(2048);
        let wire = format!("HTTP/1.1 200 OK\r\nX-Big: {big}\r\n\r\n");
        sock.write_all(wire.as_bytes()).ok();
    });
    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .max_header_bytes(256)
            .timeout(Some(Duration::from_secs(5))),
    );
    let err = client
        .get(format!("http://127.0.0.1:{port}/big"))
        .expect_err("oversized header must fail");
    assert!(
        matches!(err, Error::HeaderTooLarge { max: 256, .. }),
        "got: {err:?}"
    );
    server.join().expect("join");

    // Small header block followed immediately by a body larger than `max_header_bytes` succeeds.
    let (ok_port, ok_srv) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        let body = "z".repeat(512);
        let wire = format!("HTTP/1.1 200 OK\r\nContent-Length: 512\r\n\r\n{body}");
        sock.write_all(wire.as_bytes()).ok();
    });
    let small_limit_client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .max_header_bytes(64)
            .timeout(Some(Duration::from_secs(5))),
    );
    let resp = small_limit_client
        .get(format!("http://127.0.0.1:{ok_port}/fit"))
        .expect("header fits while body exceeds cap");
    assert_eq!(resp.read_to_end_limited(1024).expect("body").len(), 512);
    ok_srv.join().expect("join");

    // Too many headers rejected.
    let raw = b"HTTP/1.1 200 OK\r\nX-1: a\r\nX-2: b\r\nX-3: c\r\n\r\n";
    let err = parse_response_head(raw, 2).expect_err("too many headers");
    assert!(
        matches!(err, Error::TooManyHeaders { count: 3, max: 2 }),
        "got: {err:?}"
    );
}

#[test]
fn crlf_injection_and_invalid_urls_rejected_before_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    listener.set_nonblocking(true).ok();
    let client = direct_client();
    let base = format!("http://127.0.0.1:{port}/ok");

    for bad_req in [
        Request::get(base.as_str()).header("X-Test", "ok\r\nX-Injected: 1"),
        Request::get(base.as_str()).header("X-Test", "ok\nX-Injected: 1"),
        Request::get(base.as_str()).header("X-Test", "ok\rX-Injected: 1"),
        Request::get(base.as_str()).header("X-Test", "ok\0nul"),
        Request::get(base.as_str()).header("X-Bad\r\nName", "v"),
        Request::get(base.as_str()).header("X-Bad Name", "v"),
        Request::get(base.as_str()).header("X-Bad:Name", "v"),
        Request::get(base.as_str()).header("", "v"),
        Request::get(base.as_str()).header("Transfer-Encoding", "chunked"),
        Request::get(base.as_str()).header("Content-Length", "0"),
    ] {
        let err = client.send(&bad_req).expect_err("must reject bad header");
        assert!(matches!(err, Error::InvalidHeader(_)), "got: {err:?}");
    }

    for bad_url in [
        format!("http://127.0.0.1:{port}/ HTTP/1.1\r\nX-Evil: 1"),
        "ftp://127.0.0.1/file".to_owned(),
        format!("http://user:pass@127.0.0.1:{port}/"),
        format!("http://127.0.0.1\\@127.0.0.1:{port}/"),
        "http://127.0.0.1:0/".to_owned(),
    ] {
        let err = client.get(bad_url).expect_err("must reject bad URL");
        assert!(matches!(err, Error::InvalidUrl(_)), "got: {err:?}");
    }

    let mut hdrs = Headers::new();
    assert!(matches!(
        hdrs.append("X-A", "1\r\n2"),
        Err(Error::InvalidHeader(_))
    ));
    assert!(Url::parse("http://::1/").is_err());

    // Missing TLS connector for HTTPS fails before dialing.
    let tls_err = client
        .get(format!("https://127.0.0.1:{port}/"))
        .expect_err("HTTPS without TLS connector must fail");
    assert!(matches!(tls_err, Error::Tls(_)), "got: {tls_err:?}");

    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn timeout_handling_for_headers_body_tls_and_zero() {
    // Zero timeout expires immediately.
    let err = direct_client()
        .send(&Request::get("http://127.0.0.1:1/zero").timeout(Duration::ZERO))
        .expect_err("zero timeout");
    assert!(err.is_timeout(), "got: {err:?}");
    assert!(err.to_string().to_ascii_lowercase().contains("timeout"));

    // Stalled response headers.
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (port, server) = spawn_once(move |_sock| {
        release_rx.recv_timeout(Duration::from_secs(5)).ok();
    });
    let err = direct_client()
        .send(&Request::get(format!("http://127.0.0.1:{port}/stall")).timeout(Duration::from_millis(150)))
        .expect_err("stalled headers must time out");
    assert!(matches!(err, Error::Timeout(_)), "got: {err:?}");
    assert!(err.to_string().to_ascii_lowercase().contains("timeout"));
    release_tx.send(()).ok();
    server.join().expect("join");

    // Stalled response body after headers arrive promptly.
    let (body_tx, body_rx) = mpsc::channel::<()>();
    let (body_port, body_srv) = spawn_once(move |mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nabc")
            .ok();
        body_rx.recv_timeout(Duration::from_secs(5)).ok();
    });
    let resp = direct_client()
        .send(
            &Request::get(format!("http://127.0.0.1:{body_port}/slowbody"))
                .timeout(Duration::from_millis(150)),
        )
        .expect("headers should arrive");
    let body_err = resp
        .read_to_end_limited(256)
        .expect_err("stalled body must time out");
    assert!(matches!(body_err, Error::Timeout(_)), "got: {body_err:?}");
    body_tx.send(()).ok();
    body_srv.join().expect("join");

    // Stalled TLS handshake.
    let (tls_tx, tls_rx) = mpsc::channel::<()>();
    let (tls_port, tls_srv) = spawn_once(move |_sock| {
        tls_rx.recv_timeout(Duration::from_secs(5)).ok();
    });
    let tls_client = Client::with_config(ClientConfig::new().proxy(ProxyConfig::None))
        .with_tls(Arc::new(StallingTls));
    let tls_err = tls_client
        .send(
            &Request::get(format!("https://127.0.0.1:{tls_port}/tls"))
                .timeout(Duration::from_millis(150)),
        )
        .expect_err("stalled TLS handshake must time out");
    assert!(matches!(tls_err, Error::Timeout(_)), "got: {tls_err:?}");
    assert!(tls_err.to_string().to_ascii_lowercase().contains("timeout"));
    tls_tx.send(()).ok();
    tls_srv.join().expect("join");
}

#[test]
fn rejects_dual_te_cl_and_conflicting_content_length_and_smuggling() {
    let (port, server) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n0\r\n\r\n",
        )
        .ok();
    });
    let err = direct_client()
        .get(format!("http://127.0.0.1:{port}/smuggle"))
        .expect_err("dual TE+CL must fail");
    assert!(matches!(err, Error::InvalidResponse(_)), "got: {err:?}");
    server.join().expect("join");

    for bad_head in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nContent-Length: 5, 6\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nContent-Length: +5\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nContent-Length: \r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999999\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, chunked\r\n\r\n"[..],
        &b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nContent-Length : 5\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nX-Fold: a\r\n b\r\n\r\n"[..],
        &b"HTTP/1.1 200 OK\r\nX-Bare: a\nb\r\n\r\n"[..],
        &b"HTTP/2.0 200 OK\r\n\r\n"[..],
        &b"HTTP/1.1 999 Odd\r\n\r\n"[..],
    ] {
        let err = parse_response_head(bad_head, 32).expect_err("must reject malformed head");
        assert!(matches!(err, Error::InvalidResponse(_)), "got: {err:?}");
    }

    // Identical duplicate Content-Length values are accepted per RFC 9112 section 6.3.
    let parsed = parse_response_head(
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\n",
        32,
    )
    .expect("identical duplicate CL");
    assert_eq!(parsed.content_length, Some(5));

    // Truncated fixed-length body reports UnexpectedEof.
    let (trunc_port, trunc_srv) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhi")
            .ok();
    });
    let resp = direct_client()
        .get(format!("http://127.0.0.1:{trunc_port}/trunc"))
        .expect("headers ok");
    let err = resp
        .read_to_end_limited(64)
        .expect_err("truncated body must fail");
    assert!(
        matches!(&err, Error::Io(e) if e.kind() == ErrorKind::UnexpectedEof),
        "got: {err:?}"
    );
    trunc_srv.join().expect("join");
}

struct SlowTls(Duration);

impl TlsConnector for SlowTls {
    fn connect(&self, _host: &str, stream: Box<dyn IoStream>) -> Result<Box<dyn IoStream>> {
        thread::sleep(self.0);
        Ok(stream)
    }
}

#[test]
fn review_regressions_deadlines_cidr_connect_1xx_framing_extensions_and_header_count() {
    // Expired connect_deadline is caught right after tls.connect instead of being reset to header_timeout.
    let (tx, rx) = mpsc::channel::<()>();
    let (port, srv) = spawn_once(move |_sock| {
        rx.recv_timeout(Duration::from_secs(5)).ok();
    });
    let slow_client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .connect_timeout(Some(Duration::from_millis(40)))
            .header_timeout(Some(Duration::from_secs(5)))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(SlowTls(Duration::from_millis(120))));
    let err = slow_client
        .get(format!("https://127.0.0.1:{port}/slow-tls"))
        .expect_err("expired connect deadline after TLS must fail");
    assert!(matches!(err, Error::Timeout(_)), "got: {err:?}");
    tx.send(()).ok();
    srv.join().expect("join");

    // NO_PROXY IPv4 and IPv6 CIDR prefixes (including /0 and out-of-range masks).
    assert!(matches_no_proxy("10.0.0.0/8", "10.25.3.4", 443));
    assert!(!matches_no_proxy("10.0.0.0/8", "11.0.0.1", 443));
    assert!(matches_no_proxy("192.168.0.0/16", "192.168.42.9", 80));
    assert!(!matches_no_proxy("192.168.0.0/16", "192.169.0.1", 80));
    assert!(matches_no_proxy("0.0.0.0/0", "203.0.113.5", 443));
    assert!(!matches_no_proxy("0.0.0.0/0", "::1", 443));
    assert!(matches_no_proxy("fc00::/7", "fd12:3456::1", 443));
    assert!(!matches_no_proxy("fc00::/7", "fe00::1", 443));
    assert!(matches_no_proxy("fe80::/10", "febf::1", 443));
    assert!(!matches_no_proxy("fe80::/10", "fec0::1", 443));
    assert!(matches_no_proxy("::1/128", "::1", 8443));
    assert!(!matches_no_proxy("::1/128", "::2", 8443));
    assert!(matches_no_proxy("::/0", "2001:db8::1", 443));
    assert!(!matches_no_proxy("10.0.0.0/33", "10.0.0.1", 80));
    assert!(!matches_no_proxy("::1/129", "::1", 80));
    assert!(!matches_no_proxy("10.0.0.0/8", "example.com", 80));

    // CONNECT skips 1xx interim responses before 200 Connection Established.
    let (p_port, p_srv) = spawn_once(|mut sock| {
        let _req = read_request_head(&mut sock);
        sock.write_all(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 Connection Established\r\n\r\n",
        )
        .ok();
        let _inner = read_request_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .ok();
    });
    let proxy_client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::url(format!("http://127.0.0.1:{p_port}")))
            .timeout(Some(Duration::from_secs(5))),
    )
    .with_tls(Arc::new(RecordingTls {
        hosts: Arc::new(Mutex::new(Vec::new())),
    }));
    let resp = proxy_client
        .get("https://target.example/interim")
        .expect("CONNECT after 100 Continue");
    assert_eq!(resp.read_to_end_limited(16).expect("ok"), b"ok");
    p_srv.join().expect("join");

    // parse_response_head reports BodyFraming::None directly for 1xx, 204, and 304.
    for raw in [
        &b"HTTP/1.1 100 Continue\r\n\r\n"[..],
        &b"HTTP/1.1 204 No Content\r\nContent-Length: 10\r\n\r\n"[..],
        &b"HTTP/1.1 304 Not Modified\r\nContent-Length: 42\r\n\r\n"[..],
    ] {
        let head = parse_response_head(raw, 16).expect("valid nobody head");
        assert_eq!(head.framing, BodyFraming::None);
    }

    // RFC 9112 section 7.1.1 chunk extensions: quoted escapes allowed, malformed forms rejected.
    let mut ok_ext = ChunkedReader::new(&b"2;a=\"x\\\"y\\\\;z\";flag\r\nhi\r\n0\r\n\r\n"[..]);
    let mut out = Vec::new();
    ok_ext.read_to_end(&mut out).expect("valid quoted extension");
    assert_eq!(out, b"hi");
    for bad in [
        &b"2;\r\nhi\r\n0\r\n\r\n"[..],
        &b"2; \r\nhi\r\n0\r\n\r\n"[..],
        &b"2;a=\r\nhi\r\n0\r\n\r\n"[..],
        &b"2;=1\r\nhi\r\n0\r\n\r\n"[..],
        &b"2;a=\"unterminated\r\nhi\r\n0\r\n\r\n"[..],
        &b"2;a=\"escaped\\\"\r\nhi\r\n0\r\n\r\n"[..],
        &b"2;a=\"1\"extra\r\nhi\r\n0\r\n\r\n"[..],
        &b"2;a=1 \r\nhi\r\n0\r\n\r\n"[..],
    ] {
        let mut r = ChunkedReader::new(bad);
        out.clear();
        assert_eq!(
            r.read_to_end(&mut out).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }

    // Generated headers (Host, Connection, User-Agent, Content-Length) count toward max_headers.
    let decoy = TcpListener::bind("127.0.0.1:0").expect("bind decoy");
    let d_port = decoy.local_addr().expect("addr").port();
    decoy.set_nonblocking(true).ok();
    let tight = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .user_agent("ua/1")
            .max_headers(3),
    );
    let err = tight
        .send(&Request::post(format!("http://127.0.0.1:{d_port}/p")).body(b"x".to_vec()))
        .expect_err("Host+Connection+User-Agent+Content-Length=4 exceeds max_headers=3");
    assert!(
        matches!(err, Error::TooManyHeaders { count: 4, max: 3 }),
        "got: {err:?}"
    );
    assert_eq!(decoy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

struct BogusCountReader {
    prefix: &'static [u8],
    pos: usize,
    over_write: bool,
}

impl Read for BogusCountReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.prefix.len() {
            let take = buf.len().min(self.prefix.len() - self.pos);
            buf[..take].copy_from_slice(&self.prefix[self.pos..self.pos + take]);
            self.pos += take;
            return Ok(take);
        }
        Ok(buf.len() + 1)
    }
}

impl Write for BogusCountReader {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(if self.over_write { buf.len() + 1 } else { buf.len() })
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl IoStream for BogusCountReader {
    fn set_read_timeout(&mut self, _: Option<Duration>) -> io::Result<()> { Ok(()) }
    fn set_write_timeout(&mut self, _: Option<Duration>) -> io::Result<()> { Ok(()) }
}

struct BogusTls(&'static [u8], bool);

impl TlsConnector for BogusTls {
    fn connect(&self, _: &str, _: Box<dyn IoStream>) -> Result<Box<dyn IoStream>> {
        Ok(Box::new(BogusCountReader { prefix: self.0, pos: 0, over_write: self.1 }))
    }
}

#[test]
fn guards_overreporting_readers_geometric_read_head_and_duplicate_host() {
    let is_invalid = |err: Error| {
        assert!(matches!(&err, Error::Io(e) if e.kind() == ErrorKind::InvalidData), "got: {err:?}");
    };
    let mut bad_head = BogusCountReader { prefix: b"", pos: 0, over_write: false };
    let mut seed = Vec::new();
    is_invalid(read_head(&mut bad_head, &mut seed, 64).expect_err("over-read in read_head"));

    let mut out = [0u8; 16];
    for prefix in [&b""[..], &b"4\r\n"[..]] {
        let mut r = ChunkedReader::new(BogusCountReader { prefix, pos: 0, over_write: false });
        assert_eq!(r.read(&mut out).unwrap_err().kind(), ErrorKind::InvalidData);
        assert_eq!(r.read(&mut out).unwrap_err().kind(), ErrorKind::InvalidData);
    }

    // Over-reporting write, fixed-length BodyReader, and UntilEof read_to_end_limited counts.
    let sink = TcpListener::bind("127.0.0.1:0").expect("bind sink");
    let url = format!("https://127.0.0.1:{}/", sink.local_addr().expect("addr").port());
    let via = |p: &'static [u8], ow| direct_client().with_tls(Arc::new(BogusTls(p, ow)));
    is_invalid(via(b"", true).get(url.as_str()).expect_err("over-write"));
    let mut resp = via(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n", false)
        .get(url.as_str())
        .expect("fixed head");
    assert_eq!(resp.body().read(&mut out).unwrap_err().kind(), ErrorKind::InvalidData);
    assert!(resp.body().read(&mut out).is_err());
    let resp = via(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n", false)
        .get(url.as_str())
        .expect("eof head");
    is_invalid(resp.read_to_end_limited(4).expect_err("over-read before limit"));
    drop(sink);

    // Geometric growth for read_head across 32 KiB+ headers, clamped to max_header_bytes.
    let big_head = format!("HTTP/1.1 200 OK\r\nX-Pad: {}\r\n\r\n", "a".repeat(32 * 1024));
    let mut wire = big_head.as_bytes().to_vec();
    wire.extend_from_slice(b"tail");
    for (limit, expected_cap) in [(64 * 1024, 64 * 1024), (40 * 1024, 40 * 1024)] {
        let mut cursor = wire.as_slice();
        seed.clear();
        let got = read_head(&mut cursor, &mut seed, limit).expect("32 KiB header");
        assert_eq!(got, big_head.as_bytes());
        assert_eq!(seed, b"tail");
        assert_eq!(got.capacity(), expected_cap);
    }

    // Duplicate Host headers (case-insensitive) are rejected before dialing.
    let decoy = TcpListener::bind("127.0.0.1:0").expect("bind decoy");
    let d_port = decoy.local_addr().expect("addr").port();
    decoy.set_nonblocking(true).ok();
    let dup = Request::get(format!("http://127.0.0.1:{d_port}/"))
        .header("Host", "a.example")
        .header("host", "b.example");
    let err = direct_client().send(&dup).expect_err("duplicate Host");
    assert!(matches!(err, Error::InvalidHeader(_)), "got: {err:?}");
    assert_eq!(decoy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}
