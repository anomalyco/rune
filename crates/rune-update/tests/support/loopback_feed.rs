//! Reusable raw `TcpListener` loopback HTTP feed server (`127.0.0.1:0`) for integration and
//! Phase-C subprocess torture suites.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct RouteResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RouteResponse {
    pub fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: vec![(
                "Content-Type".to_owned(),
                "application/octet-stream".to_owned(),
            )],
            body: body.into(),
        }
    }

    pub fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

/// Ephemeral `127.0.0.1:0` HTTP/1.1 keep-alive server with dynamic route registration.
pub struct LoopbackFeedServer {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, RouteResponse>>>,
    accepts: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackFeedServer {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let addr = listener.local_addr().expect("local_addr");
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let accepts = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let r_clone = routes.clone();
        let a_clone = accepts.clone();
        let s_clone = stop.clone();
        let handle = thread::spawn(move || {
            while !s_clone.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        a_clone.fetch_add(1, Ordering::Relaxed);
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
                        handle_conn(stream, &r_clone);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            routes,
            accepts,
            stop,
            handle: Some(handle),
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn set_route(&self, path: impl Into<String>, resp: RouteResponse) {
        if let Ok(mut map) = self.routes.lock() {
            map.insert(path.into(), resp);
        }
    }

    pub fn accept_count(&self) -> usize {
        self.accepts.load(Ordering::Relaxed)
    }
}

impl Drop for LoopbackFeedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        TcpStream::connect(self.addr).ok();
        if let Some(h) = self.handle.take() {
            h.join().ok();
        }
    }
}

fn handle_conn(mut stream: TcpStream, routes: &Mutex<HashMap<String, RouteResponse>>) {
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    loop {
        let mut req_line = String::new();
        match reader.read_line(&mut req_line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let path = req_line.split_whitespace().nth(1).unwrap_or("/").to_owned();
        let mut if_none_match = None;
        let mut close_requested = false;
        loop {
            let mut hdr = String::new();
            match reader.read_line(&mut hdr) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let t = hdr.trim();
                    if t.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = t.split_once(':') {
                        if k.eq_ignore_ascii_case("if-none-match") {
                            if_none_match = Some(v.trim().to_owned());
                        } else if k.eq_ignore_ascii_case("connection")
                            && v.trim().eq_ignore_ascii_case("close")
                        {
                            close_requested = true;
                        }
                    }
                }
            }
        }

        let found = routes.lock().ok().and_then(|m| m.get(&path).cloned());
        match found {
            Some(resp) => {
                let etag = resp
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
                    .map(|(_, v)| v.as_str());
                if let (Some(inm), Some(cur)) = (if_none_match.as_deref(), etag)
                    && inm == cur
                {
                    let head = format!(
                        "HTTP/1.1 304 Not Modified\r\nETag: {cur}\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
                    );
                    if stream.write_all(head.as_bytes()).is_err() {
                        break;
                    }
                } else {
                    let mut head = format!("HTTP/1.1 {} OK\r\n", resp.status);
                    for (k, v) in &resp.headers {
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                    head.push_str(&format!(
                        "Content-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        resp.body.len()
                    ));
                    if stream.write_all(head.as_bytes()).is_err()
                        || stream.write_all(&resp.body).is_err()
                    {
                        break;
                    }
                }
                stream.flush().ok();
            }
            None => {
                stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .ok();
                break;
            }
        }
        if close_requested {
            break;
        }
    }
}
