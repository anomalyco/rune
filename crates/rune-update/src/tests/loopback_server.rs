//! Ephemeral `127.0.0.1:0` raw `TcpListener` fault-injection HTTP server for torture tests.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Clone)]
pub(super) enum FaultBehavior {
    Normal {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    EtagCached {
        etag_header: String,
        expected_inm: String,
        body: Vec<u8>,
    },
    Always304,
    Redirect302 {
        location: String,
    },
    MidStreamRst {
        declared_len: usize,
        partial: Vec<u8>,
    },
    OversizedBody {
        body: Vec<u8>,
    },
}

pub(super) struct LoopbackFaultServer {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, FaultBehavior>>>,
    accepts: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    last_headers: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackFaultServer {
    pub(super) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local_addr");
        let routes = Arc::new(Mutex::new(HashMap::new()));
        let accepts = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let last_headers = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let r = routes.clone();
        let a = accepts.clone();
        let reqs = requests.clone();
        let lh = last_headers.clone();
        let s = stop.clone();

        let handle = thread::spawn(move || {
            while !s.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        a.fetch_add(1, Ordering::Relaxed);
                        stream.set_nonblocking(false).ok();
                        stream.set_nodelay(true).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
                        serve_conn(stream, &r, &reqs, &lh);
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
            requests,
            last_headers,
            stop,
            handle: Some(handle),
        }
    }

    pub(super) fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    pub(super) fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub(super) fn route(&self, path: &str, behavior: FaultBehavior) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_owned(), behavior);
    }

    pub(super) fn accept_count(&self) -> usize {
        self.accepts.load(Ordering::Relaxed)
    }

    pub(super) fn request_count(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }

    pub(super) fn last_headers(&self) -> Vec<(String, String)> {
        self.last_headers.lock().unwrap().clone()
    }
}

impl Drop for LoopbackFaultServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        TcpStream::connect(self.addr).ok();
        if let Some(h) = self.handle.take() {
            h.join().ok();
        }
    }
}

fn serve_conn(
    mut stream: TcpStream,
    routes: &Mutex<HashMap<String, FaultBehavior>>,
    requests: &AtomicUsize,
    last_headers: &Mutex<Vec<(String, String)>>,
) {
    let Ok(rstream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(rstream);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
        let mut hdrs = Vec::new();
        let mut inm = None;
        let mut close = false;
        loop {
            let mut h = String::new();
            match reader.read_line(&mut h) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let t = h.trim();
                    if t.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = t.split_once(':') {
                        let key = k.trim().to_owned();
                        let val = v.trim().to_owned();
                        if key.eq_ignore_ascii_case("if-none-match") {
                            inm = Some(val.clone());
                        } else if key.eq_ignore_ascii_case("connection")
                            && val.eq_ignore_ascii_case("close")
                        {
                            close = true;
                        }
                        hdrs.push((key, val));
                    }
                }
            }
        }
        requests.fetch_add(1, Ordering::Relaxed);
        *last_headers.lock().unwrap() = hdrs;

        let behavior = routes.lock().unwrap().get(&path).cloned();
        let Some(behavior) = behavior else {
            stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .ok();
            break;
        };

        match behavior {
            FaultBehavior::Normal {
                status,
                headers,
                body,
            } => {
                let mut head = format!("HTTP/1.1 {status} OK\r\n");
                for (k, v) in &headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str(&format!(
                    "Content-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                    body.len()
                ));
                if stream.write_all(head.as_bytes()).is_err() || stream.write_all(&body).is_err() {
                    break;
                }
            }
            FaultBehavior::EtagCached {
                etag_header,
                expected_inm,
                body,
            } => {
                if inm.as_deref() == Some(expected_inm.as_str()) {
                    let head = format!(
                        "HTTP/1.1 304 Not Modified\r\nETag: {etag_header}\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
                    );
                    if stream.write_all(head.as_bytes()).is_err() {
                        break;
                    }
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nETag: {etag_header}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(head.as_bytes()).is_err()
                        || stream.write_all(&body).is_err()
                    {
                        break;
                    }
                }
            }
            FaultBehavior::Always304 => {
                stream
                    .write_all(
                        b"HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
                    )
                    .ok();
            }
            FaultBehavior::Redirect302 { location } => {
                let head = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(head.as_bytes()).ok();
                break;
            }
            FaultBehavior::MidStreamRst {
                declared_len,
                partial,
            } => {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(head.as_bytes()).ok();
                stream.write_all(&partial).ok();
                stream.flush().ok();
                stream.shutdown(Shutdown::Both).ok();
                break;
            }
            FaultBehavior::OversizedBody { body } => {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).ok();
                stream.write_all(&body).ok();
                break;
            }
        }
        stream.flush().ok();
        if close {
            break;
        }
    }
}
