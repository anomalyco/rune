//! Loopback-only HTTP endpoint serving [`crate::snapshot`] as JSON with DNS-rebinding guards and
//! bounded concurrent connection handling.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::{is_loopback_ip, snapshot};

const MAX_CONCURRENT_CLIENTS: usize = 8;
const MAX_HEADER_BYTES: usize = 8 * 1024;
const IO_TIMEOUT: Duration = Duration::from_millis(250);
const BUSY_WRITE_TIMEOUT: Duration = Duration::from_millis(50);
#[cfg(not(target_arch = "wasm32"))]
const HEADER_DEADLINE: Duration = Duration::from_millis(500);

struct SlotGuard(Arc<AtomicUsize>);

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Get,
    Head,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reject {
    BadRequest,
    Forbidden,
    MethodNotAllowed,
    RequestTimeout,
    HeadersTooLarge,
}

impl Reject {
    fn write_to(self, stream: &mut TcpStream) {
        let (status, extra) = match self {
            Self::BadRequest => ("400 Bad Request", ""),
            Self::Forbidden => ("403 Forbidden", ""),
            Self::MethodNotAllowed => ("405 Method Not Allowed", "allow: GET, HEAD\r\n"),
            Self::RequestTimeout => ("408 Request Timeout", ""),
            Self::HeadersTooLarge => ("431 Request Header Fields Too Large", ""),
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\n{extra}content-length: 0\r\nx-content-type-options: nosniff\r\ncache-control: no-store\r\nconnection: close\r\n\r\n"
        )
        .ok();
    }
}

fn parse_host_port(host: &str) -> Option<(&str, Option<u16>)> {
    if host.starts_with('[') {
        let end = host.find(']')?;
        let name = &host[..=end];
        let rest = &host[end + 1..];
        if rest.is_empty() {
            return Some((name, None));
        }
        let port_str = rest.strip_prefix(':')?;
        if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return Some((name, Some(port_str.parse::<u16>().ok()?)));
    }
    if let Some((name, port_str)) = host.split_once(':') {
        if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return Some((name, Some(port_str.parse::<u16>().ok()?)));
    }
    Some((host, None))
}

fn is_allowed_host(raw: &str, port: u16) -> bool {
    let Some((name, host_port)) = parse_host_port(raw.trim()) else {
        return false;
    };
    let name_ok = name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "[::1]";
    let port_ok = match host_port {
        Some(p) => p == port,
        None => port == 80,
    };
    name_ok && port_ok
}

fn validate_request(head: &[u8], port: u16) -> Result<Method, Reject> {
    let text = core::str::from_utf8(head).map_err(|_| Reject::BadRequest)?;
    let mut lines = text.split("\r\n");
    let req_line = lines.next().ok_or(Reject::BadRequest)?;
    let mut parts = req_line.split(' ');
    let method_str = parts.next().ok_or(Reject::BadRequest)?;
    let target = parts.next().ok_or(Reject::BadRequest)?;
    let version = parts.next().ok_or(Reject::BadRequest)?;
    if parts.next().is_some() {
        return Err(Reject::BadRequest);
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") || !target.starts_with('/') {
        return Err(Reject::BadRequest);
    }
    let method = match method_str {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        _ => return Err(Reject::MethodNotAllowed),
    };

    let mut saw_host = false;
    let mut saw_origin = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(Reject::BadRequest)?;
        if name.is_empty() || name.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(Reject::BadRequest);
        }
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            if saw_host {
                return Err(Reject::BadRequest);
            }
            saw_host = true;
            if !is_allowed_host(value, port) {
                return Err(Reject::Forbidden);
            }
        } else if name.eq_ignore_ascii_case("origin") {
            if saw_origin {
                return Err(Reject::Forbidden);
            }
            saw_origin = true;
            let Some(authority) = value.strip_prefix("http://") else {
                return Err(Reject::Forbidden);
            };
            if !is_allowed_host(authority, port) {
                return Err(Reject::Forbidden);
            }
        } else if name.eq_ignore_ascii_case("sec-fetch-site")
            && !value.eq_ignore_ascii_case("same-origin")
            && !value.eq_ignore_ascii_case("none")
        {
            return Err(Reject::Forbidden);
        }
    }
    if !saw_host {
        return Err(Reject::BadRequest);
    }
    Ok(method)
}

fn read_request_head(stream: &mut TcpStream) -> Result<Vec<u8>, Reject> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    #[cfg(not(target_arch = "wasm32"))]
    let start = crate::now();
    loop {
        #[cfg(not(target_arch = "wasm32"))]
        if start.elapsed() >= HEADER_DEADLINE {
            return Err(Reject::RequestTimeout);
        }
        let remaining = MAX_HEADER_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            return Err(Reject::HeadersTooLarge);
        }
        let to_read = chunk.len().min(remaining);
        match stream.read(&mut chunk[..to_read]) {
            Ok(0) => return Err(Reject::BadRequest),
            Ok(n) => {
                let scan_from = buf.len().saturating_sub(3);
                buf.extend_from_slice(&chunk[..n]);
                if let Some(rel) = buf[scan_from..].windows(4).position(|w| w == b"\r\n\r\n") {
                    buf.truncate(scan_from + rel);
                    return Ok(buf);
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(Reject::RequestTimeout);
            }
            Err(_) => return Err(Reject::BadRequest),
        }
    }
}

fn handle_client(mut stream: TcpStream, port: u16) {
    stream.set_read_timeout(Some(IO_TIMEOUT)).ok();
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok();
    let method = match read_request_head(&mut stream).and_then(|head| validate_request(&head, port))
    {
        Ok(method) => method,
        Err(reject) => {
            reject.write_to(&mut stream);
            return;
        }
    };
    let json = snapshot().map(|s| s.to_json());
    let body = json.as_deref().unwrap_or("null");
    let header_res = write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nx-content-type-options: nosniff\r\ncache-control: no-store\r\nconnection: close\r\n\r\n",
        body.len()
    );
    if header_res.is_ok() && method == Method::Get {
        stream.write_all(body.as_bytes()).ok();
    }
}

/// Answers validated `GET`/`HEAD` requests on loopback `addr` with a fresh [`snapshot`] as JSON.
///
/// Rejects non-loopback bind addresses, non-loopback `Host` headers, cross-origin `Origin` or
/// `Sec-Fetch-Site` headers, and methods other than `GET`/`HEAD`. Connections are handled
/// concurrently up to a small bounded cap with short read/write timeouts.
pub fn serve(addr: SocketAddr) -> io::Result<SocketAddr> {
    if !is_loopback_ip(addr.ip()) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "procwatch::serve only binds to loopback addresses",
        ));
    }
    let listener = TcpListener::bind(addr)?;
    let bound = listener.local_addr()?;
    let port = bound.port();
    let active = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("procwatch-http".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(stream) => stream,
                    Err(err) => {
                        if err.kind() != ErrorKind::Interrupted {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        continue;
                    }
                };
                if !stream.peer_addr().is_ok_and(|p| is_loopback_ip(p.ip())) {
                    continue;
                }
                let acquired = active.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < MAX_CONCURRENT_CLIENTS).then_some(n + 1)
                });
                if acquired.is_err() {
                    stream.set_write_timeout(Some(BUSY_WRITE_TIMEOUT)).ok();
                    stream
                        .write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        )
                        .ok();
                    continue;
                }
                let guard = SlotGuard(Arc::clone(&active));
                std::thread::Builder::new()
                    .name("procwatch-conn".into())
                    .spawn(move || {
                        let _guard = guard;
                        handle_client(stream, port);
                    })
                    .ok();
            }
        })?;
    Ok(bound)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn send(addr: SocketAddr, req: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn serve_enforces_loopback_method_host_origin_and_concurrency() {
        let non_loopback: SocketAddr = "0.0.0.0:0".parse().unwrap();
        assert_eq!(serve(non_loopback).unwrap_err().kind(), ErrorKind::InvalidInput);

        let addr = serve("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = addr.port();

        // Hold one silent connection open to verify the accept loop is not blocked.
        let _stalled = TcpStream::connect(addr).unwrap();

        let ok = send(addr, &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"));
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
        let ok_local = send(
            addr,
            &format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: http://localhost:{port}\r\nSec-Fetch-Site: same-origin\r\n\r\n"),
        );
        assert!(ok_local.starts_with("HTTP/1.1 200 OK\r\n"), "{ok_local}");

        let head = send(addr, &format!("HEAD / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"));
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(head.ends_with("\r\n\r\n"), "{head}");

        let post = send(addr, &format!("POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"));
        assert!(post.starts_with("HTTP/1.1 405 "), "{post}");

        let no_host = send(addr, "GET / HTTP/1.1\r\n\r\n");
        assert!(no_host.starts_with("HTTP/1.1 400 "), "{no_host}");

        let rebind = send(addr, &format!("GET / HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"));
        assert!(rebind.starts_with("HTTP/1.1 403 "), "{rebind}");

        let wrong_port = send(addr, &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", port.wrapping_add(1)));
        assert!(wrong_port.starts_with("HTTP/1.1 403 "), "{wrong_port}");

        let bad_origin = send(
            addr,
            &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\n\r\n"),
        );
        assert!(bad_origin.starts_with("HTTP/1.1 403 "), "{bad_origin}");

        let null_origin = send(
            addr,
            &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: null\r\n\r\n"),
        );
        assert!(null_origin.starts_with("HTTP/1.1 403 "), "{null_origin}");

        let cross_site = send(
            addr,
            &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: cross-site\r\n\r\n"),
        );
        assert!(cross_site.starts_with("HTTP/1.1 403 "), "{cross_site}");
    }
}
