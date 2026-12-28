//! Tests for `UpdaterConfig::download_idle_timeout` and silence-based download timeouts.

#![forbid(unsafe_code)]

use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use rune_sha::Sha256;

use crate::config::{DEFAULT_DOWNLOAD_TIMEOUT, UpdaterConfig};
use crate::engine::UpdateEngine;
use crate::feed::{CheckCtx, Feed, FeedOutcome};
use crate::model::{Checksum, Payload, PayloadFormat, UpdateError, UpdateErrorKind};
use crate::store::MemoryUpdateStore;
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};

struct DummyFeed;

impl Feed for DummyFeed {
    fn id(&self) -> &str {
        "dummy"
    }

    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(FeedOutcome::UpToDate)
    }
}

#[derive(Default)]
struct RecordingTransport {
    calls: Mutex<Vec<(&'static str, HttpRequest, Option<Duration>)>>,
    body: Vec<u8>,
}

impl RecordingTransport {
    fn new(body: Vec<u8>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            body,
        }
    }

    fn take_calls(&self) -> Vec<(&'static str, HttpRequest, Option<Duration>)> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

impl Transport for RecordingTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.calls.lock().unwrap().push(("get", req.clone(), None));
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: Box::new(Cursor::new(self.body.clone())),
        })
    }

    fn get_with_idle_timeout(
        &self,
        req: &HttpRequest,
        idle_timeout: Option<Duration>,
    ) -> Result<HttpResponse, TransportError> {
        self.calls
            .lock()
            .unwrap()
            .push(("get_with_idle_timeout", req.clone(), idle_timeout));
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: Box::new(Cursor::new(self.body.clone())),
        })
    }
}

fn payload_for(url: String, bytes: &[u8]) -> Payload {
    let sum = Sha256::digest(bytes);
    Payload {
        url,
        size: bytes.len() as u64,
        checksum: Checksum::Sha256(sum),
        format: PayloadFormat::RawBinary,
        signature: None,
        deltas: Vec::new(),
    }
}

fn read_http_head(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(0) | Err(_) => break,
            Ok(_) => buf.push(byte[0]),
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rune-update-idle-{name}-{}-{n}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn config_defaults_optional_total_timeout_and_validation() {
    let default_cfg = UpdaterConfig::new("Acme", "1.0.0");
    assert_eq!(default_cfg.download_idle_timeout, None);
    assert_eq!(default_cfg.download_timeout, None);
    assert_eq!(
        default_cfg.effective_download_timeout(),
        DEFAULT_DOWNLOAD_TIMEOUT
    );
    assert_eq!(
        default_cfg.effective_download_total_timeout(),
        Some(DEFAULT_DOWNLOAD_TIMEOUT)
    );
    assert_eq!(default_cfg.effective_download_idle_timeout(), None);
    default_cfg.validate().expect("default config is valid");

    // Idle timeout set without total timeout -> total timeout turns off.
    let idle_only = UpdaterConfig::new("Acme", "1.0.0")
        .with_download_idle_timeout(Duration::from_secs(30));
    assert_eq!(
        idle_only.effective_download_idle_timeout(),
        Some(Duration::from_secs(30))
    );
    assert_eq!(idle_only.effective_download_total_timeout(), None);
    idle_only.validate().expect("idle-only config is valid");

    // Both idle timeout and total timeout set -> both are active.
    let both = UpdaterConfig::new("Acme", "1.0.0")
        .with_download_idle_timeout(Duration::from_secs(30))
        .with_download_timeout(Duration::from_secs(7200));
    assert_eq!(
        both.effective_download_idle_timeout(),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        both.effective_download_total_timeout(),
        Some(Duration::from_secs(7200))
    );
    both.validate().expect("combined config is valid");

    // Zero idle timeout fails validation.
    let zero = UpdaterConfig::new("Acme", "1.0.0").with_download_idle_timeout(Duration::ZERO);
    assert!(zero.validate().is_err());
}

#[test]
fn engine_routes_download_timeouts_to_transport_preserving_defaults() {
    let data = b"verified-payload-bytes".to_vec();
    let payload = payload_for("https://updates.example.com/app.bin".to_owned(), &data);
    let dir = temp_dir("routing");

    // 1) Default (no idle timeout): calls Transport::get with DEFAULT_DOWNLOAD_TIMEOUT.
    let transport = Arc::new(RecordingTransport::new(data.clone()));
    let engine = UpdateEngine::new(
        UpdaterConfig::new("Acme", "1.0.0"),
        Arc::new(DummyFeed),
        transport.clone(),
        Arc::new(MemoryUpdateStore::default()),
    );
    let p1 = engine
        .download_verified_payload(&payload, &dir, "default.bin", |_| {})
        .expect("default download");
    assert_eq!(std::fs::read(&p1).unwrap(), data);
    let calls = transport.take_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "get");
    assert_eq!(calls[0].1.timeout, Some(DEFAULT_DOWNLOAD_TIMEOUT));
    assert_eq!(calls[0].2, None);

    // 2) Idle timeout set without download_timeout: calls get_with_idle_timeout with timeout=None.
    let engine_idle = UpdateEngine::new(
        UpdaterConfig::new("Acme", "1.0.0").with_download_idle_timeout(Duration::from_secs(30)),
        Arc::new(DummyFeed),
        transport.clone(),
        Arc::new(MemoryUpdateStore::default()),
    );
    engine_idle
        .download_verified_payload(&payload, &dir, "idle.bin", |_| {})
        .expect("idle download");
    let calls = transport.take_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "get_with_idle_timeout");
    assert_eq!(calls[0].1.timeout, None);
    assert_eq!(calls[0].2, Some(Duration::from_secs(30)));

    // 3) Both idle timeout and download_timeout set: forwards both.
    let engine_both = UpdateEngine::new(
        UpdaterConfig::new("Acme", "1.0.0")
            .with_download_idle_timeout(Duration::from_secs(30))
            .with_download_timeout(Duration::from_secs(900)),
        Arc::new(DummyFeed),
        transport.clone(),
        Arc::new(MemoryUpdateStore::default()),
    );
    engine_both
        .download_verified_payload(&payload, &dir, "both.bin", |_| {})
        .expect("both download");
    let calls = transport.take_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "get_with_idle_timeout");
    assert_eq!(calls[0].1.timeout, Some(Duration::from_secs(900)));
    assert_eq!(calls[0].2, Some(Duration::from_secs(30)));

    // 4) Delta patch downloads also route download_idle_timeout through get_with_idle_timeout.
    #[cfg(feature = "delta")]
    {
        use crate::model::{DeltaPatch, PatchFormat};

        let patch = DeltaPatch {
            format: PatchFormat::RunePatchV1,
            from_sha256: "00".repeat(32),
            from_version: Some("1.0.0".to_owned()),
            to_sha256: "11".repeat(32),
            url: "https://updates.example.com/app.rnpatch".to_owned(),
            size: data.len() as u64,
            checksum: payload.checksum,
            signature: None,
        };
        let base_dir = dir.join("base");
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&base_dir).unwrap();
        // The dummy body is not a valid patch archive, so apply fails after issuing the request.
        engine_idle
            .stream_and_apply_delta(&base_dir, &patch, &out_dir, None, &|_, _, _| {})
            .ok();
        let calls = transport.take_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "get_with_idle_timeout");
        assert_eq!(calls[0].1.url, patch.url);
        assert_eq!(calls[0].1.timeout, None);
        assert_eq!(calls[0].2, Some(Duration::from_secs(30)));
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn slow_download_finishes_past_idle_and_transport_default_when_bytes_keep_arriving() {
    let chunks = [
        &b"chunk-01"[..],
        &b"chunk-02"[..],
        &b"chunk-03"[..],
        &b"chunk-04"[..],
        &b"chunk-05"[..],
        &b"chunk-06"[..],
    ];
    let full: Vec<u8> = chunks.iter().flat_map(|c| c.iter().copied()).collect();
    let total_len = full.len();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept");
        sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
        read_http_head(&mut sock);
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\n\r\n");
        sock.write_all(head.as_bytes()).unwrap();
        sock.flush().ok();
        for chunk in chunks {
            thread::sleep(Duration::from_millis(45));
            sock.write_all(chunk).unwrap();
            sock.flush().ok();
        }
    });

    // Transport default is 100 ms, idle limit is 150 ms, total transfer is ~270 ms.
    let transport = Arc::new(UreqTransport::new().with_timeout(Duration::from_millis(100)));
    let cfg =
        UpdaterConfig::new("Acme", "1.0.0").with_download_idle_timeout(Duration::from_millis(150));
    let engine = UpdateEngine::new(
        cfg,
        Arc::new(DummyFeed),
        transport,
        Arc::new(MemoryUpdateStore::default()),
    );
    let payload = payload_for(format!("http://127.0.0.1:{port}/payload.bin"), &full);
    let dir = temp_dir("slow-ok");

    let started = rune_core::time::now();
    let path = engine
        .download_verified_payload(&payload, &dir, "payload.bin", |_| {})
        .expect("slow download receiving bytes must finish");
    assert_eq!(std::fs::read(&path).unwrap(), full);
    assert!(started.elapsed() >= Duration::from_millis(200));

    server.join().expect("server");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn stalled_download_fails_after_idle_timeout_while_without_idle_total_cap_applies() {
    let full = b"0123456789abcdef0123456789abcdef".to_vec();
    let first_half = full[..16].to_vec();
    let total_len = full.len();

    let (done_tx, done_rx) = mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        // First connection: send half and stall.
        let (mut sock, _) = listener.accept().expect("accept 1");
        sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
        read_http_head(&mut sock);
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n"
        );
        sock.write_all(head.as_bytes()).unwrap();
        sock.write_all(&first_half).unwrap();
        sock.flush().ok();
        done_rx.recv_timeout(Duration::from_secs(5)).ok();
        drop(sock);

        // Second connection: trickle past a 120 ms total timeout.
        let (mut sock2, _) = listener.accept().expect("accept 2");
        sock2.set_read_timeout(Some(Duration::from_secs(5))).ok();
        read_http_head(&mut sock2);
        sock2.write_all(head.as_bytes()).unwrap();
        sock2.flush().ok();
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(40));
            if sock2.write_all(b"a").is_err() {
                break;
            }
            sock2.flush().ok();
        }
    });

    let dir = temp_dir("stalled");
    let payload = payload_for(format!("http://127.0.0.1:{port}/payload.bin"), &full);

    // 1) With download_idle_timeout = 100 ms and no total timeout: fails promptly on silence.
    let engine_idle = UpdateEngine::new(
        UpdaterConfig::new("Acme", "1.0.0").with_download_idle_timeout(Duration::from_millis(100)),
        Arc::new(DummyFeed),
        Arc::new(UreqTransport::new()),
        Arc::new(MemoryUpdateStore::default()),
    );
    let started = rune_core::time::now();
    let err = engine_idle
        .download_verified_payload(&payload, &dir, "stalled.bin", |_| {})
        .expect_err("stalled download must fail after idle limit");
    assert!(
        matches!(err.kind(), UpdateErrorKind::Io(_)),
        "expected Io timeout error, got {err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    done_tx.send(()).ok();

    // 2) With download_idle_timeout = None and download_timeout = 120 ms: unchanged total cap.
    let engine_total = UpdateEngine::new(
        UpdaterConfig::new("Acme", "1.0.0").with_download_timeout(Duration::from_millis(120)),
        Arc::new(DummyFeed),
        Arc::new(UreqTransport::new()),
        Arc::new(MemoryUpdateStore::default()),
    );
    let started2 = rune_core::time::now();
    let err2 = engine_total
        .download_verified_payload(&payload, &dir, "total.bin", |_| {})
        .expect_err("total download_timeout must still fire when idle timeout is unset");
    assert!(
        matches!(err2.kind(), UpdateErrorKind::Io(_)),
        "expected Io timeout error, got {err2:?}"
    );
    assert!(started2.elapsed() < Duration::from_secs(2));

    server.join().expect("server");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn loopback_keepalive_reuse_clears_previous_idle_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept");
        sock.set_read_timeout(Some(Duration::from_secs(5))).ok();

        // Request 1: fast keep-alive response.
        read_http_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok")
            .unwrap();
        sock.flush().ok();

        // Request 2 on the SAME socket: delay body by 150 ms (> request 1's 60 ms idle limit).
        read_http_head(&mut sock);
        sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n")
            .unwrap();
        sock.flush().ok();
        thread::sleep(Duration::from_millis(150));
        sock.write_all(b"done").unwrap();
        sock.flush().ok();
    });

    let transport = UreqTransport::new();
    let req1 = HttpRequest {
        url: format!("http://127.0.0.1:{port}/one"),
        headers: Vec::new(),
        timeout: None,
    };
    let mut r1 = transport
        .get_with_idle_timeout(&req1, Some(Duration::from_millis(60)))
        .expect("req1");
    let mut b1 = Vec::new();
    r1.body.read_to_end(&mut b1).expect("read req1");
    assert_eq!(b1, b"ok");
    drop(r1);

    let req2 = HttpRequest {
        url: format!("http://127.0.0.1:{port}/two"),
        headers: Vec::new(),
        timeout: Some(Duration::from_secs(2)),
    };
    let mut r2 = transport.get(&req2).expect("req2");
    let mut b2 = Vec::new();
    r2.body
        .read_to_end(&mut b2)
        .expect("reused socket must not inherit req1's 60 ms idle timeout");
    assert_eq!(b2, b"done");

    server.join().expect("server");
}

#[test]
fn stalled_resumable_download_fails_on_idle_keeps_part_and_resumes_with_range() {
    let first_half = b"0123456789abcdef".to_vec();
    let tail_chunks = [&b"ghijklmn"[..], &b"opqrstuv"[..], &b"wxyz0123"[..]];
    let mut full = first_half.clone();
    for chunk in tail_chunks {
        full.extend_from_slice(chunk);
    }
    let total_len = full.len();
    let offset = first_half.len();
    let rem_len = total_len - offset;

    let (stall_release_tx, stall_release_rx) = mpsc::channel();
    let recorded_req2 = Arc::new(Mutex::new(String::new()));
    let recorded_req2_srv = Arc::clone(&recorded_req2);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        // Attempt 1: send first half with strong ETag, then go silent.
        let (mut sock1, _) = listener.accept().expect("accept 1");
        sock1.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let req1 = read_http_head(&mut sock1);
        assert!(
            !req1.to_ascii_lowercase().contains("\r\nrange:"),
            "first request must not send Range: {req1}"
        );
        let head1 = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nETag: \"v1-etag\"\r\nConnection: close\r\n\r\n"
        );
        sock1.write_all(head1.as_bytes()).unwrap();
        sock1.write_all(&first_half).unwrap();
        sock1.flush().ok();
        stall_release_rx.recv_timeout(Duration::from_secs(5)).ok();
        drop(sock1);

        // Attempt 2: expect Range + If-Range, reply 206 Partial Content with trickled tail.
        let (mut sock2, _) = listener.accept().expect("accept 2");
        sock2.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let req2 = read_http_head(&mut sock2);
        *recorded_req2_srv.lock().unwrap() = req2;
        let last_byte = total_len - 1;
        let head2 = format!(
            "HTTP/1.1 206 Partial Content\r\n\
             Content-Range: bytes {offset}-{last_byte}/{total_len}\r\n\
             Content-Length: {rem_len}\r\n\
             ETag: \"v1-etag\"\r\n\
             Connection: close\r\n\r\n"
        );
        sock2.write_all(head2.as_bytes()).unwrap();
        sock2.flush().ok();
        for chunk in tail_chunks {
            thread::sleep(Duration::from_millis(40));
            sock2.write_all(chunk).unwrap();
            sock2.flush().ok();
        }
    });

    let root = temp_dir("idle-resume");
    let resume_dir = root.join("updates");
    let dest_dir = root.join("dest");
    let payload = payload_for(format!("http://127.0.0.1:{port}/app.bin"), &full);
    let engine = UpdateEngine::new(
        UpdaterConfig::new("Acme", "1.0.0")
            .with_updates_dir(&resume_dir)
            .with_resume_downloads(true)
            .with_download_idle_timeout(Duration::from_millis(120)),
        Arc::new(DummyFeed),
        Arc::new(UreqTransport::new().with_timeout(Duration::from_secs(10))),
        Arc::new(MemoryUpdateStore::default()),
    );

    // 1) First attempt stalls after 16 bytes -> fails after the 120 ms idle limit and keeps .part.
    let started = rune_core::time::now();
    let err = engine
        .download_verified_payload(&payload, &dest_dir, "app.bin", |_| {})
        .expect_err("stalled resumable download must fail after idle limit");
    let elapsed = started.elapsed();
    assert!(
        matches!(err.kind(), UpdateErrorKind::Io(_)),
        "expected Io timeout error, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "resumable idle timeout took too long ({elapsed:?})"
    );
    stall_release_tx.send(()).ok();

    let part_files: Vec<_> = std::fs::read_dir(&resume_dir)
        .expect("read resume_dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "part"))
        .collect();
    assert_eq!(part_files.len(), 1, "expected one .part file after stall");
    assert_eq!(
        std::fs::metadata(&part_files[0]).unwrap().len(),
        offset as u64,
        ".part file must retain the bytes received before stall"
    );

    // 2) Second attempt resumes with Range: bytes=16- and completes verification.
    let final_path = engine
        .download_verified_payload(&payload, &dest_dir, "app.bin", |_| {})
        .expect("resumed download must finish");
    assert_eq!(std::fs::read(&final_path).unwrap(), full);

    let req2 = recorded_req2.lock().unwrap().to_ascii_lowercase();
    assert!(
        req2.contains(&format!("\r\nrange: bytes={offset}-\r\n")),
        "resumed request must send Range header: {req2}"
    );
    assert!(
        req2.contains("\r\nif-range: \"v1-etag\"\r\n"),
        "resumed request must send If-Range validator: {req2}"
    );

    let leftover_parts: Vec<_> = std::fs::read_dir(&resume_dir)
        .expect("read resume_dir")
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name();
            let s = name.to_string_lossy();
            s.ends_with(".part") || s.ends_with(".part.meta")
        })
        .collect();
    assert!(
        leftover_parts.is_empty(),
        "completed download must clean up .part files"
    );

    server.join().expect("server");
    std::fs::remove_dir_all(&root).ok();
}
