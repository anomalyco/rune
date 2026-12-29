//! Unit and loopback tests for `Method` and HTTP/1.1 request head serialization.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use crate::client::{Client, ClientConfig};
use crate::headers::{DEFAULT_MAX_HEADER_BYTES, DEFAULT_MAX_HEADERS, read_head};
use crate::message::{Method, Request, build_request_head, validate_request_headers};
use crate::proxy::{ProxyConfig, ProxyEndpoint};
use crate::url::{Scheme, Url};

fn serialize_head(request: &Request, http_proxy: Option<&ProxyEndpoint>) -> String {
    let url = Url::parse(&request.url).expect("parse url");
    let flags = validate_request_headers(&request.headers, None, DEFAULT_MAX_HEADERS)
        .expect("validate headers");
    let raw = build_request_head(
        request,
        &url,
        flags,
        None,
        http_proxy,
        DEFAULT_MAX_HEADER_BYTES,
        DEFAULT_MAX_HEADERS,
    )
    .expect("build request head");
    String::from_utf8(raw).expect("utf-8 request head")
}

#[test]
fn method_tokens_and_display() {
    let cases = [
        (Method::Get, "GET"),
        (Method::Head, "HEAD"),
        (Method::Post, "POST"),
        (Method::Put, "PUT"),
        (Method::Delete, "DELETE"),
        (Method::Patch, "PATCH"),
    ];
    for (method, expected) in cases {
        assert_eq!(method.as_str(), expected);
        assert_eq!(method.to_string(), expected);
    }
}

#[test]
fn request_head_content_length_by_method() {
    // Methods with body semantics send `Content-Length: 0` when no body is attached.
    for (method, token) in [
        (Method::Post, "POST"),
        (Method::Put, "PUT"),
        (Method::Patch, "PATCH"),
    ] {
        let head = serialize_head(&Request::new(method, "http://example.test/item"), None);
        assert!(head.starts_with(&format!("{token} /item HTTP/1.1\r\n")), "got: {head}");
        assert!(head.contains("Content-Length: 0\r\n"), "got: {head}");
    }

    // Other methods omit `Content-Length` when no body is attached.
    for (method, token) in [
        (Method::Get, "GET"),
        (Method::Head, "HEAD"),
        (Method::Delete, "DELETE"),
    ] {
        let head = serialize_head(&Request::new(method, "http://example.test/item"), None);
        assert!(head.starts_with(&format!("{token} /item HTTP/1.1\r\n")), "got: {head}");
        assert!(!head.contains("Content-Length:"), "got: {head}");
    }

    // Explicit bodies (non-empty and empty) serialize exact byte lengths.
    let patch_body = serialize_head(
        &Request::new(Method::Patch, "http://example.test/item").body(b"{\"a\":1}".to_vec()),
        None,
    );
    assert!(patch_body.starts_with("PATCH /item HTTP/1.1\r\n"), "got: {patch_body}");
    assert!(patch_body.contains("Content-Length: 7\r\n"), "got: {patch_body}");

    let patch_empty = serialize_head(
        &Request::new(Method::Patch, "http://example.test/item").body(Vec::new()),
        None,
    );
    assert!(patch_empty.starts_with("PATCH /item HTTP/1.1\r\n"), "got: {patch_empty}");
    assert!(patch_empty.contains("Content-Length: 0\r\n"), "got: {patch_empty}");

    // Plain-HTTP proxy requests use absolute-form with `PATCH`.
    let proxy = ProxyEndpoint {
        scheme: Scheme::Http,
        host: "proxy.example".to_owned(),
        port: 8080,
        auth_header: None,
    };
    let proxied = serialize_head(
        &Request::new(Method::Patch, "http://example.test/item?v=2"),
        Some(&proxy),
    );
    assert!(
        proxied.starts_with("PATCH http://example.test/item?v=2 HTTP/1.1\r\n"),
        "got: {proxied}"
    );
    assert!(proxied.contains("Content-Length: 0\r\n"), "got: {proxied}");
}

#[test]
fn loopback_patch_with_and_without_body() {
    let client = Client::with_config(
        ClientConfig::new()
            .proxy(ProxyConfig::None)
            .connect_timeout(Some(Duration::from_secs(5)))
            .header_timeout(Some(Duration::from_secs(5)))
            .timeout(Some(Duration::from_secs(5))),
    );

    // PATCH with body.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept");
        sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
        sock.set_write_timeout(Some(Duration::from_secs(5))).ok();
        let mut seed = Vec::new();
        let raw = read_head(&mut sock, &mut seed, DEFAULT_MAX_HEADER_BYTES).expect("read head");
        let head = String::from_utf8(raw).expect("utf-8 head");
        assert!(head.starts_with("PATCH /items/1 HTTP/1.1\r\n"), "got: {head}");
        assert!(head.contains("Content-Length: 12\r\n"), "got: {head}");
        while seed.len() < 12 {
            let mut buf = [0u8; 16];
            let n = sock.read(&mut buf).expect("read patch body");
            assert!(n > 0);
            seed.extend_from_slice(&buf[..n]);
        }
        assert_eq!(seed, b"{\"ok\":true!}");
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\npatched")
            .ok();
    });

    let resp = client
        .send(
            &Request::new(Method::Patch, format!("http://127.0.0.1:{port}/items/1"))
                .header("Content-Type", "application/json")
                .body(b"{\"ok\":true!}".to_vec()),
        )
        .expect("PATCH with body");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.read_to_end_limited(32).expect("body"), b"patched");
    server.join().expect("join");

    // PATCH without body sends `Content-Length: 0`.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept");
        sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
        sock.set_write_timeout(Some(Duration::from_secs(5))).ok();
        let mut seed = Vec::new();
        let raw = read_head(&mut sock, &mut seed, DEFAULT_MAX_HEADER_BYTES).expect("read head");
        let head = String::from_utf8(raw).expect("utf-8 head");
        assert!(head.starts_with("PATCH /items/2 HTTP/1.1\r\n"), "got: {head}");
        assert!(head.contains("Content-Length: 0\r\n"), "got: {head}");
        assert!(seed.is_empty());
        sock.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").ok();
    });

    let resp = client
        .send(&Request::new(
            Method::Patch,
            format!("http://127.0.0.1:{port}/items/2"),
        ))
        .expect("PATCH without body");
    assert_eq!(resp.status(), 204);
    assert!(resp.read_to_end_limited(16).expect("empty body").is_empty());
    server.join().expect("join");
}
