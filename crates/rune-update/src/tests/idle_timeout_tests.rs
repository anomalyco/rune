//! Tests for `UpdaterConfig::download_idle_timeout` and `Transport::get_with_idle_timeout`.

#![forbid(unsafe_code)]

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_sha::Sha256;

use crate::config::{DEFAULT_DOWNLOAD_TIMEOUT, UpdaterConfig};
use crate::engine::UpdateEngine;
use crate::feed::{CheckCtx, Feed, FeedOutcome};
use crate::model::{Checksum, Payload, PayloadFormat, UpdateError};
use crate::store::MemoryUpdateStore;
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-upd-idle-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

struct NoopFeed;

impl Feed for NoopFeed {
    fn id(&self) -> &str {
        "noop"
    }

    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(FeedOutcome::UpToDate)
    }
}

struct CaptureTransport {
    body: Vec<u8>,
    seen: Mutex<Vec<(Option<Duration>, Option<Duration>)>>,
}

impl Transport for CaptureTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.get_with_idle_timeout(req, None)
    }

    fn get_with_idle_timeout(
        &self,
        req: &HttpRequest,
        idle_timeout: Option<Duration>,
    ) -> Result<HttpResponse, TransportError> {
        self.seen.lock().unwrap().push((req.timeout, idle_timeout));
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: Box::new(Cursor::new(self.body.clone())),
        })
    }
}

fn make_payload(url: &str, data: &[u8]) -> Payload {
    Payload {
        format: PayloadFormat::RawBinary,
        url: url.to_owned(),
        size: data.len() as u64,
        checksum: Checksum::Sha256(Sha256::digest(data)),
        signature: None,
        deltas: Vec::new(),
    }
}

#[test]
fn config_timeout_semantics_and_transport_propagation() {
    let tmp = TempDir::new("config");
    let data = b"hello idle timeout".to_vec();
    let payload = make_payload("https://example.com/app.bin", &data);

    // Default: 1h total timeout, no idle timeout.
    let def = UpdaterConfig::new("Demo", "1.0.0");
    assert_eq!(def.download_idle_timeout, None);
    assert_eq!(
        def.effective_download_total_timeout(),
        Some(DEFAULT_DOWNLOAD_TIMEOUT)
    );
    assert!(def.validate().is_ok());

    // Zero idle timeout is rejected by validate().
    let zero = UpdaterConfig::new("Demo", "1.0.0").with_download_idle_timeout(Duration::ZERO);
    assert!(zero.validate().is_err());

    // Idle timeout without explicit total timeout clears the total-transfer deadline.
    let idle_only =
        UpdaterConfig::new("Demo", "1.0.0").with_download_idle_timeout(Duration::from_secs(30));
    assert_eq!(idle_only.effective_download_total_timeout(), None);
    assert!(idle_only.validate().is_ok());

    // Explicit total timeout is preserved alongside idle timeout.
    let both = UpdaterConfig::new("Demo", "1.0.0")
        .with_download_idle_timeout(Duration::from_secs(30))
        .with_download_timeout(Duration::from_secs(7200));
    assert_eq!(
        both.effective_download_total_timeout(),
        Some(Duration::from_secs(7200))
    );

    for (cfg, expected) in [
        (def, (Some(DEFAULT_DOWNLOAD_TIMEOUT), None)),
        (idle_only.clone(), (None, Some(Duration::from_secs(30)))),
        (
            idle_only.with_resume_downloads(true),
            (None, Some(Duration::from_secs(30))),
        ),
        (
            both,
            (Some(Duration::from_secs(7200)), Some(Duration::from_secs(30))),
        ),
    ] {
        let t = Arc::new(CaptureTransport {
            body: data.clone(),
            seen: Mutex::new(Vec::new()),
        });
        let engine = UpdateEngine::new(
            cfg,
            Arc::new(NoopFeed),
            t.clone(),
            Arc::new(MemoryUpdateStore::default()),
        );
        let out = engine
            .download_verified_payload(&payload, tmp.path(), "app.bin", |_| {})
            .unwrap();
        assert_eq!(fs::read(out).unwrap(), data);
        assert_eq!(*t.seen.lock().unwrap(), vec![expected]);
    }
}

#[cfg(all(debug_assertions, feature = "net"))]
#[test]
fn loopback_idle_timeout_stalls_and_resumes_and_allows_slow_trickle() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    use crate::model::UpdateErrorKind;
    use crate::transport::UreqTransport;

    fn read_head(sock: &mut std::net::TcpStream) -> String {
        let mut buf = [0u8; 1024];
        let mut seen = Vec::new();
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            seen.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&seen).into_owned()
    }

    // 1. Stall after 4 bytes -> fails on idle timeout -> keeps `.part` -> resumes via Range.
    let tmp = TempDir::new("loopback");
    let updates = tmp.path().join("updates");
    let dest = tmp.path().join("dest");
    let data = b"0123456789abcdef".to_vec();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let data_srv = data.clone();

    let server = thread::spawn(move || {
        // Request 1: send first 4 bytes, then go silent.
        let (mut s1, _) = listener.accept().unwrap();
        let _ = read_head(&mut s1);
        let head1 = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"idle-1\"\r\nConnection: close\r\n\r\n",
            data_srv.len()
        );
        s1.write_all(head1.as_bytes()).unwrap();
        s1.write_all(&data_srv[..4]).unwrap();
        s1.flush().unwrap();
        stop_rx.recv_timeout(Duration::from_secs(5)).ok();
        drop(s1);

        // Request 2: expect Range: bytes=4- and finish cleanly.
        let (mut s2, _) = listener.accept().unwrap();
        let req2 = read_head(&mut s2);
        assert!(req2.contains("Range: bytes=4-\r\n"), "req2={req2}");
        assert!(req2.contains("If-Range: \"idle-1\"\r\n"), "req2={req2}");
        let tail = &data_srv[4..];
        let head2 = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-{}/{}\r\nContent-Length: {}\r\nETag: \"idle-1\"\r\nConnection: close\r\n\r\n",
            data_srv.len() - 1,
            data_srv.len(),
            tail.len()
        );
        s2.write_all(head2.as_bytes()).unwrap();
        s2.write_all(tail).unwrap();
        s2.flush().unwrap();
    });

    let payload = make_payload(&format!("http://{addr}/app.bin"), &data);
    let cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_updates_dir(&updates)
        .with_resume_downloads(true)
        .with_download_idle_timeout(Duration::from_millis(150));
    let engine = UpdateEngine::new(
        cfg,
        Arc::new(NoopFeed),
        Arc::new(UreqTransport::new()),
        Arc::new(MemoryUpdateStore::default()),
    );

    let started = rune_core::time::now();
    let err = engine
        .download_verified_payload(&payload, &dest, "app.bin", |_| {})
        .expect_err("stalled download must fail after idle timeout");
    assert!(matches!(err.kind(), UpdateErrorKind::Io(_)));
    assert!(started.elapsed() < Duration::from_secs(3));
    stop_tx.send(()).ok();

    let out = engine
        .download_verified_payload(&payload, &dest, "app.bin", |_| {})
        .expect("resumed download after idle timeout succeeds");
    assert_eq!(fs::read(out).unwrap(), data);
    server.join().unwrap();

    // 2. Slow trickle finishes past both the transport's short default total timeout (120ms) and
    //    the 450ms idle timeout because bytes keep arriving every 80ms (~640ms total).
    let trickle_data = b"abcdefgh".to_vec();
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let server2 = thread::spawn(move || {
        let (mut s, _) = listener2.accept().unwrap();
        let _ = read_head(&mut s);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n")
            .unwrap();
        s.flush().unwrap();
        for b in b"abcdefgh" {
            thread::sleep(Duration::from_millis(80));
            s.write_all(&[*b]).unwrap();
            s.flush().unwrap();
        }
    });

    let payload2 = make_payload(&format!("http://{addr2}/slow.bin"), &trickle_data);
    let cfg2 = UpdaterConfig::new("Demo", "1.0.0")
        .with_download_idle_timeout(Duration::from_millis(450));
    let transport2 = Arc::new(UreqTransport::new().with_timeout(Duration::from_millis(120)));
    let engine2 = UpdateEngine::new(
        cfg2,
        Arc::new(NoopFeed),
        transport2,
        Arc::new(MemoryUpdateStore::default()),
    );
    let t0 = rune_core::time::now();
    let out2 = engine2
        .download_verified_payload(&payload2, &dest, "slow.bin", |_| {})
        .expect("slow trickle must finish when bytes keep arriving");
    assert_eq!(fs::read(out2).unwrap(), trickle_data);
    assert!(t0.elapsed() >= Duration::from_millis(450));
    server2.join().unwrap();
}
