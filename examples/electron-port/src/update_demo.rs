//! Self-contained `rune-update` loopback demo for `electron-port`:
//! spins up a local HTTP/1.1 demo feed off the UI thread serving a real Ed25519-signed `schema: 1`
//! `latest.json` (built with `rune_update::packaging::build_and_sign_manifest`) and verified
//! payload, drives `UpdateEngine` + `UpdaterService` through Checking -> Available -> Downloading
//! -> Ready, verifies the staged payload's SHA-256 on install, and routes `"Restart to Update"`
//! (`request_restart`) through `AppHandle::request_quit_then(QuitReason::Update, ...)` ->
//! `App::on_quit_request_with_reason` -> `tx.relaunch()` without overwriting the running binary.

#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune::{AppHandle, QuitReason, Tx, Waker};
use rune_update::config::UpdaterConfig;
use rune_update::engine::UpdateEngine;
use rune_update::feed::{FeedOutcome, StaticJsonFeed};
use rune_update::machine::{Target, View};
use rune_update::model::{
    BuildChannel, Checksum, InstallKind, LinuxPkgKind, Payload, StagePhase, TargetArch, TargetOs,
    TargetPlatform,
};
use rune_update::packaging::manifest::{
    ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest, generate_keypair,
    sha256_checksum,
};
use rune_update::platform::{Platform, Report, StageStep};
use rune_update::service::{QuitDecision, QuitRequester, Ticket, UpdaterService};
use rune_update::store::MemoryUpdateStore;
use rune_update::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use rune_update::trust::{SignatureMode, TrustPolicy};

use crate::state::{APP_ID, Workspace};

pub(crate) const CURRENT_VERSION: &str = "0.1.0";
pub(crate) const DEMO_RELEASE_VERSION: &str = "0.2.0";
const DEMO_RELEASE_NOTES: &str = "Ed25519 + SHA-256 loopback demo (relaunches current binary)";
const DEMO_MANIFEST_URL: &str = "https://demo.local/latest.json";
const DEMO_PAYLOAD_PATH: &str = "/electron-port-0.2.0.tar.zst";

/// Explicit UI-facing state machine for the in-app `rune-update` demo status bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpdateDemoState {
    Idle,
    Checking,
    Available {
        version: String,
        notes: String,
    },
    Downloading {
        version: String,
        downloaded: u64,
        total: u64,
        step: &'static str,
    },
    Ready {
        version: String,
        notes: String,
    },
    AwaitingQuit {
        version: String,
        notes: String,
    },
    Installing {
        version: String,
    },
    Error(String),
}

/// RAII managed staging directory removed automatically when the demo platform or updater drops.
struct ManagedStagingDir(PathBuf);

impl ManagedStagingDir {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ManagedStagingDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// Local loopback HTTP/1.1 server serving a freshly generated Ed25519-signed `latest.json`
/// manifest and a deterministic verified payload so `cargo run -p electron-port` works offline
/// out of the box in both debug and release builds.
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

    fn engine(&self) -> UpdateEngine {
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

fn get_or_start_server(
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

/// Minimal loopback `Transport` routing `https://demo.local/<path>` to the local demo feed
/// listener so `StaticJsonFeed` + `UpdateEngine` work identically in debug and release builds.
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

#[derive(Clone)]
struct StagedArtifact {
    path: PathBuf,
    checksum: Checksum,
    size: u64,
}

/// `rune_update::platform::Platform` driving the verified local loopback feed, keeping the staged
/// payload on disk inside an RAII temp directory, and re-verifying its SHA-256 on `install()`.
struct LoopbackDemoPlatform {
    server: Arc<DemoFeedServer>,
    staging_dir: ManagedStagingDir,
    offered_payload: Mutex<Option<Payload>>,
    staged_artifact: Mutex<Option<StagedArtifact>>,
}

impl Platform for LoopbackDemoPlatform {
    fn version(&self) -> &str {
        CURRENT_VERSION
    }

    fn check(&self) -> Result<Option<Target>, String> {
        let engine = self.server.engine();
        match engine
            .check_feed(current_platform(), &[])
            .map_err(|e| e.to_string())?
        {
            FeedOutcome::Available(cand) => {
                *self
                    .offered_payload
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = cand.offer.payload.clone();
                Ok(Some(Target::Restart(cand.offer.version)))
            }
            FeedOutcome::UpToDate
            | FeedOutcome::NotModified
            | FeedOutcome::NoTarget
            | FeedOutcome::RolloutDeferred { .. } => Ok(None),
        }
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let payload = self
            .offered_payload
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "no checked payload available to download".to_owned())?;
        let engine = self.server.engine();
        let path = engine
            .download_verified_payload(
                &payload,
                self.staging_dir.path(),
                "release.tar.zst",
                |phase| match phase {
                    StagePhase::Downloading { downloaded, total } => {
                        report(
                            StageStep::Downloading { delta: false },
                            downloaded,
                            total.unwrap_or(payload.size),
                        );
                    }
                    StagePhase::Verifying => {
                        report(StageStep::Verifying, payload.size, payload.size);
                    }
                    _ => {}
                },
            )
            .map_err(|e| e.to_string())?;
        *self
            .staged_artifact
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(StagedArtifact {
            path,
            checksum: payload.checksum,
            size: payload.size,
        });
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        let staged = self
            .staged_artifact
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "no staged update artifact found on disk".to_owned())?;
        let bytes = std::fs::read(&staged.path).map_err(|e| {
            format!(
                "reading staged update artifact {}: {e}",
                staged.path.display()
            )
        })?;
        if bytes.len() as u64 != staged.size {
            return Err(format!(
                "staged update artifact size mismatch: expected {}, got {}",
                staged.size,
                bytes.len()
            ));
        }
        let actual = sha256_checksum(&bytes);
        if actual != staged.checksum {
            return Err("staged update artifact SHA-256 verification failed".to_owned());
        }
        Ok(())
    }

    fn relaunches(&self) -> bool {
        true
    }
}

pub(crate) fn current_platform() -> TargetPlatform {
    let os = TargetOs::current().unwrap_or(TargetOs::Linux);
    let arch = TargetArch::current().unwrap_or(TargetArch::X86_64);
    let install = match os {
        TargetOs::Macos => InstallKind::MacosApp,
        TargetOs::Windows => InstallKind::WindowsBundle,
        TargetOs::Linux => InstallKind::Linux(LinuxPkgKind::AppImage),
    };
    TargetPlatform { os, arch, install }
}

/// Manages the loopback demo feed and `UpdaterService` lifecycle for `Workspace`.
pub(crate) struct UpdateDemo {
    pub(crate) state: UpdateDemoState,
    server_slot: Arc<Mutex<Option<Arc<DemoFeedServer>>>>,
    service: Option<UpdaterService>,
    pending_checks: Vec<Ticket>,
    pending_installs: Vec<Ticket>,
    app_handle: Option<AppHandle<Workspace>>,
}

impl Drop for UpdateDemo {
    fn drop(&mut self) {
        self.forget_pending_tickets();
        self.service = None;
    }
}

impl UpdateDemo {
    pub(crate) fn new() -> Self {
        Self {
            state: UpdateDemoState::Idle,
            server_slot: Arc::new(Mutex::new(None)),
            service: None,
            pending_checks: Vec::new(),
            pending_installs: Vec::new(),
            app_handle: None,
        }
    }

    pub(crate) fn attach(&mut self, handle: AppHandle<Workspace>) {
        self.app_handle = Some(handle);
    }

    pub(crate) fn set_scene_ready(&mut self) {
        self.state = UpdateDemoState::Ready {
            version: DEMO_RELEASE_VERSION.to_owned(),
            notes: DEMO_RELEASE_NOTES.to_owned(),
        };
    }

    pub(crate) fn set_scene_awaiting_quit(&mut self) {
        self.state = UpdateDemoState::AwaitingQuit {
            version: DEMO_RELEASE_VERSION.to_owned(),
            notes: DEMO_RELEASE_NOTES.to_owned(),
        };
    }

    pub(crate) fn ready_version(&self) -> Option<&str> {
        match &self.state {
            UpdateDemoState::Ready { version, .. }
            | UpdateDemoState::AwaitingQuit { version, .. }
            | UpdateDemoState::Installing { version } => Some(version.as_str()),
            _ => None,
        }
    }

    /// Queries the local Ed25519-signed loopback feed completely off the UI thread (including
    /// key generation, manifest signing, and loopback socket bind).
    pub(crate) fn check_for_updates(&mut self) -> String {
        if matches!(
            self.state,
            UpdateDemoState::Checking | UpdateDemoState::Downloading { .. }
        ) {
            return "Update check already in progress".to_owned();
        }
        let Some(handle) = self.app_handle.clone() else {
            return self.check_sync();
        };
        let slot = Arc::clone(&self.server_slot);
        self.state = UpdateDemoState::Checking;
        if let Err(err) = rune::task::spawn("electron-port check updates", move || {
            let outcome = get_or_start_server(&slot).and_then(|server| {
                server
                    .engine()
                    .check_feed(current_platform(), &[])
                    .map_err(|e| e.to_string())
            });
            handle.update(move |s: &mut Workspace, _: &mut Tx| match outcome {
                Ok(FeedOutcome::Available(cand)) => {
                    let version = cand.offer.version;
                    let notes = cand
                        .offer
                        .notes
                        .unwrap_or_else(|| DEMO_RELEASE_NOTES.to_owned());
                    s.status = format!("Update v{version} verified (Ed25519) — ready to download");
                    s.updater.state = UpdateDemoState::Available { version, notes };
                }
                Ok(_) => {
                    s.status = format!("Electron Port v{CURRENT_VERSION} is up to date");
                    s.updater.state = UpdateDemoState::Idle;
                }
                Err(err) => {
                    s.status = format!("Update check failed: {err}");
                    s.updater.state = UpdateDemoState::Error(err);
                }
            });
        }) {
            self.state = UpdateDemoState::Error(err.to_string());
            return format!("Update check task failed: {err}");
        }
        "Checking local loopback feed for updates…".to_owned()
    }

    fn check_sync(&mut self) -> String {
        let server = match get_or_start_server(&self.server_slot) {
            Ok(s) => s,
            Err(err) => {
                self.state = UpdateDemoState::Error(err.clone());
                return format!("Update demo server failed: {err}");
            }
        };
        match server.engine().check_feed(current_platform(), &[]) {
            Ok(FeedOutcome::Available(cand)) => {
                let version = cand.offer.version;
                let notes = cand
                    .offer
                    .notes
                    .unwrap_or_else(|| DEMO_RELEASE_NOTES.to_owned());
                self.state = UpdateDemoState::Available {
                    version: version.clone(),
                    notes,
                };
                format!("Update v{version} verified (Ed25519) — ready to download")
            }
            Ok(_) => {
                self.state = UpdateDemoState::Idle;
                format!("Electron Port v{CURRENT_VERSION} is up to date")
            }
            Err(err) => {
                self.state = UpdateDemoState::Error(err.to_string());
                format!("Update check failed: {err}")
            }
        }
    }

    /// Starts verified streaming download and staging through `UpdaterService` off the UI thread.
    pub(crate) fn download_update(&mut self) -> String {
        let Some(handle) = self.app_handle.clone() else {
            self.set_scene_ready();
            return format!("Staged verified update v{DEMO_RELEASE_VERSION} (headless)");
        };
        if self.service.is_none() {
            self.start_service(handle);
        }
        if let Some(svc) = &mut self.service {
            let ticket = svc.check();
            self.pending_checks.push(ticket);
        }
        self.state = UpdateDemoState::Downloading {
            version: DEMO_RELEASE_VERSION.to_owned(),
            downloaded: 0,
            total: 48 * 1024,
            step: "downloading",
        };
        format!("Downloading & verifying v{DEMO_RELEASE_VERSION}…")
    }

    /// Initiates `"Restart to Update"` through `UpdaterService::install()` -> `App::on_quit_request`.
    pub(crate) fn request_restart(&mut self, tx: &mut Tx) -> String {
        let Some(version) = self.ready_version().map(str::to_owned) else {
            return "No staged update ready to restart".to_owned();
        };
        self.state = UpdateDemoState::AwaitingQuit {
            version: version.clone(),
            notes: DEMO_RELEASE_NOTES.to_owned(),
        };
        if let Some(svc) = &mut self.service {
            let ticket = svc.install();
            self.pending_installs.push(ticket);
            self.poll_service(tx);
        } else {
            tx.request_quit_with_reason(QuitReason::Update);
        }
        format!("Requesting quit consent to install v{version}…")
    }

    /// Restores the `Ready` banner if the user cancels a dirty-document quit prompt.
    pub(crate) fn on_quit_cancelled(&mut self) {
        if let UpdateDemoState::AwaitingQuit { version, notes } = &self.state {
            self.state = UpdateDemoState::Ready {
                version: version.clone(),
                notes: notes.clone(),
            };
        }
    }

    pub(crate) fn on_quit(&mut self) {
        self.forget_pending_tickets();
        if let Some(svc) = &mut self.service {
            let _ = svc.quitting();
        }
    }

    pub(crate) fn poll_service(&mut self, tx: &mut Tx) {
        let Some(svc) = &mut self.service else {
            return;
        };
        let _ = svc.poll();
        // Consume every settled check/install ticket so `UpdaterService::answers` stays bounded.
        self.pending_checks
            .retain(|&t| svc.take_answer(t).is_none());
        self.pending_installs
            .retain(|&t| svc.take_answer(t).is_none());

        let snap = svc.snapshot().clone();
        match snap.state {
            View::Checking => self.state = UpdateDemoState::Checking,
            View::Downloading(ver) => {
                let (downloaded, total, step) = snap
                    .progress
                    .map(|p| (p.downloaded, p.total, p.step.as_str()))
                    .unwrap_or((0, 48 * 1024, "downloading"));
                self.state = UpdateDemoState::Downloading {
                    version: ver,
                    downloaded,
                    total,
                    step,
                };
            }
            View::Ready(ver) => {
                self.state = UpdateDemoState::Ready {
                    version: ver,
                    notes: DEMO_RELEASE_NOTES.to_owned(),
                };
            }
            View::Installing(ver) => {
                if svc.handoff_quit() {
                    self.state = UpdateDemoState::Installing { version: ver };
                } else {
                    self.state = UpdateDemoState::AwaitingQuit {
                        version: ver,
                        notes: DEMO_RELEASE_NOTES.to_owned(),
                    };
                }
            }
            View::Error(msg) => self.state = UpdateDemoState::Error(msg),
            _ => {}
        }
        if svc.take_handoff_quit() {
            if svc.relaunches() {
                tx.relaunch();
            } else {
                tx.quit();
            }
        }
    }

    fn forget_pending_tickets(&mut self) {
        if let Some(svc) = &mut self.service {
            for t in self.pending_checks.drain(..) {
                svc.forget(t);
            }
            for t in self.pending_installs.drain(..) {
                svc.forget(t);
            }
        }
    }

    fn start_service(&mut self, handle: AppHandle<Workspace>) {
        let mut cfg = UpdaterConfig::new("Electron Port", CURRENT_VERSION);
        cfg.bundle_id = APP_ID.to_owned();
        cfg.auto_check = false;
        cfg.initial_delay = Duration::from_secs(3600);
        cfg.check_interval = Duration::from_secs(3600);
        cfg.build_channel = BuildChannel::Stable;

        let slot = Arc::clone(&self.server_slot);
        let staging_path =
            std::env::temp_dir().join(format!("rune-electron-port-demo-{}", std::process::id()));

        let quit_handle = handle.clone();
        let quit_requester: QuitRequester = Arc::new(move |_attempt, reply| {
            let reply_slot = Arc::new(Mutex::new(Some(reply)));
            let wake_after = quit_handle.clone();
            quit_handle.request_quit_then(QuitReason::Update, move |approved| {
                let decision = if approved {
                    QuitDecision::Approved
                } else {
                    QuitDecision::Cancelled
                };
                if let Some(cb) = reply_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    cb(decision);
                }
                wake_after.update(|s: &mut Workspace, tx: &mut Tx| {
                    s.updater.poll_service(tx);
                });
            });
        });

        let wake_handle = handle;
        let waker: Waker = Arc::new(move || {
            wake_handle.update(|s: &mut Workspace, tx: &mut Tx| {
                s.updater.poll_service(tx);
            });
        });

        let svc = UpdaterService::start(
            &cfg,
            Box::new(move || {
                let server = get_or_start_server(&slot).ok()?;
                Some(Arc::new(LoopbackDemoPlatform {
                    server,
                    staging_dir: ManagedStagingDir::new(staging_path),
                    offered_payload: Mutex::new(None),
                    staged_artifact: Mutex::new(None),
                }) as Arc<dyn Platform>)
            }),
            Some(Arc::new(MemoryUpdateStore::default())),
            None,
            Some(quit_requester),
            Some(waker),
        );
        self.service = Some(svc);
    }
}
