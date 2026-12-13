//! Self-contained loopback HTTP/1.1 demo feed serving a freshly generated Ed25519-signed
//! `schema: 1` `latest.json` manifest and verified payload for `electron-port`.

#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune_update::config::UpdaterConfig;
use rune_update::engine::UpdateEngine;
use rune_update::feed::StaticJsonFeed;
use rune_update::packaging::manifest::{
    ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest, generate_keypair,
    sha256_checksum,
};
use rune_update::store::MemoryUpdateStore;
use rune_update::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use rune_update::trust::{SignatureMode, TrustPolicy};

use crate::state::APP_ID;
use crate::update_demo::{CURRENT_VERSION, DEMO_RELEASE_NOTES, DEMO_RELEASE_VERSION};

const DEMO_MANIFEST_URL: &str = "https://demo.local/latest.json";
const DEMO_PAYLOAD_PATH: &str = "/electron-port-0.2.0.tar.zst";

/// Local loopback HTTP/1.1 server serving an Ed25519-signed `latest.json` manifest and a
/// deterministic verified payload so `cargo run -p electron-port` works offline in debug and
/// release builds.
pub(crate) struct DemoFeedServer {
    addr: SocketAddr,
    public_key: [u8; 32],
    stop: Arc<AtomicBool>,
}

impl Drop for DemoFeedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        TcpStream::connect(self.addr).ok();
    }
}

impl DemoFeedServer {
    pub(crate) fn start() -> Result<Arc<Self>, String> {
        let kp = generate_keypair().map_err(|e| e.to_string())?;
        let payload: Vec<u8> = (0..(48 * 1024))
            .map(|i| ((i * 31 + 17) & 0xff) as u8)
            .collect();
        let checksum = sha256_checksum(&payload);
        let size = payload.len() as u64;

        let target_keys = [
            "darwin-aarch64",
            "darwin-x86_64",
            "windows-x86_64",
            "windows-aarch64",
            "linux-x86_64",
            "linux-aarch64",
        ];
        let targets = target_keys
            .into_iter()
            .map(|key| TargetArtifactInput {
                target_key: key.to_owned(),
                url: DEMO_PAYLOAD_PATH.trim_start_matches('/').to_owned(),
                size,
                checksum,
                patches: Vec::new(),
            })
            .collect();

        let manifest_json = build_and_sign_manifest(
            &ManifestBuildInput {
                app: "electron-port".to_owned(),
                artifact: "desktop".to_owned(),
                channel: "stable".to_owned(),
                sequence: 2,
                version: DEMO_RELEASE_VERSION.to_owned(),
                rollout_percent: 100,
                required: false,
                notes: Some(DEMO_RELEASE_NOTES.to_owned()),
                targets,
            },
            Some(kp.secret_key()),
        )
        .map_err(|e| e.to_string())?;

        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("bind loopback demo feed: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("read loopback demo feed addr: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let manifest_bytes = Arc::new(manifest_json.into_bytes());
        let payload_bytes = Arc::new(payload);

        thread::Builder::new()
            .name("electron-port-demo-feed".to_owned())
            .spawn(move || {
                for conn in listener.incoming() {
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = conn else { continue };
                    let m = Arc::clone(&manifest_bytes);
                    let p = Arc::clone(&payload_bytes);
                    serve_one_http(stream, &m, &p).ok();
                }
            })
            .map_err(|e| format!("spawn loopback demo feed thread: {e}"))?;

        Ok(Arc::new(Self {
            addr,
            public_key: kp.public_key,
            stop,
        }))
    }

    pub(crate) fn engine(&self) -> UpdateEngine {
        let mut config = UpdaterConfig::new("Electron Port", CURRENT_VERSION);
        config.bundle_id = APP_ID.to_owned();
        config.auto_check = false;
        config.trust = TrustPolicy {
            ed25519_public_keys: vec![self.public_key],
            signature_mode: SignatureMode::Required,
            enforce_monotonic_sequence: true,
            ..TrustPolicy::default()
        };
        let feed = Arc::new(
            StaticJsonFeed::new(DEMO_MANIFEST_URL).with_expected_identity(
                "electron-port",
                "desktop",
                "stable",
            ),
        );
        let transport = Arc::new(LoopbackDemoTransport { addr: self.addr });
        let store = Arc::new(MemoryUpdateStore::default());
        UpdateEngine::new(config, feed, transport, store)
    }
}

pub(crate) fn get_or_start_server(
    slot: &Mutex<Option<Arc<DemoFeedServer>>>,
) -> Result<Arc<DemoFeedServer>, String> {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ref existing) = *guard {
        return Ok(Arc::clone(existing));
    }
    let started = DemoFeedServer::start()?;
    *guard = Some(Arc::clone(&started));
    Ok(started)
}

fn serve_one_http(mut stream: TcpStream, manifest: &[u8], payload: &[u8]) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let path = req_line.split_whitespace().nth(1).unwrap_or("/");
    let mut header = String::new();
    loop {
        header.clear();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" || header == "\n" {
            break;
        }
    }
    let (status, content_type, body): (&str, &str, &[u8]) = match path {
        "/latest.json" => ("200 OK", "application/json", manifest),
        DEMO_PAYLOAD_PATH => ("200 OK", "application/octet-stream", payload),
        _ => ("404 Not Found", "text/plain", b"not found"),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    if path == DEMO_PAYLOAD_PATH {
        for chunk in body.chunks(8192) {
            stream.write_all(chunk)?;
            stream.flush()?;
            thread::sleep(Duration::from_millis(25));
        }
    } else {
        stream.write_all(body)?;
    }
    stream.flush()
}

struct LoopbackDemoTransport {
    addr: SocketAddr,
}

impl Transport for LoopbackDemoTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let path = req
            .url
            .strip_prefix("https://demo.local")
            .unwrap_or("/latest.json");
        let mut stream = TcpStream::connect(self.addr)
            .map_err(|e| TransportError::Network(format!("connect demo feed: {e}")))?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: demo.local\r\nConnection: close\r\n\r\n"
        )
        .map_err(|e| TransportError::Network(format!("write demo request: {e}")))?;
        stream
            .flush()
            .map_err(|e| TransportError::Network(format!("flush demo request: {e}")))?;

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| TransportError::Network(format!("read demo status: {e}")))?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| TransportError::Network("malformed demo HTTP status line".to_owned()))?;

        let mut headers = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| TransportError::Network(format!("read demo headers: {e}")))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
            }
        }
        let body: Box<dyn Read + Send> = Box::new(reader);
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}
