//! Self-contained `rune-update` loopback demo for `electron-port`:
//! spins up a local HTTP/1.1 demo feed off the UI thread serving a real Ed25519-signed `schema: 1`
//! `latest.json` (built with `rune_update::packaging::build_and_sign_manifest`) and verified
//! payload, drives `UpdateEngine` + `UpdaterService` through Checking -> Available -> Downloading
//! -> Ready, verifies the staged payload's SHA-256 on install, and routes `"Restart to Update"`
//! (`request_restart`) through `AppHandle::request_quit_then(QuitReason::Update, ...)` ->
//! `App::on_quit_request_with_reason` -> `tx.relaunch()` without overwriting the running binary.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::{AppHandle, QuitReason, Tx, Waker};
use rune_update::config::UpdaterConfig;
use rune_update::feed::FeedOutcome;
use rune_update::machine::{Target, View};
use rune_update::model::{
    BuildChannel, Checksum, InstallKind, LinuxPkgKind, Payload, StagePhase, TargetArch, TargetOs,
    TargetPlatform,
};
use rune_update::packaging::manifest::sha256_checksum;
use rune_update::platform::{Platform, Report, StageStep};
use rune_update::service::{QuitDecision, QuitRequester, Ticket, UpdaterService};
use rune_update::store::MemoryUpdateStore;

use crate::loopback_feed::{DemoFeedServer, get_or_start_server};
use crate::state::{APP_ID, Workspace};

pub(crate) const CURRENT_VERSION: &str = "0.1.0";
pub(crate) const DEMO_RELEASE_VERSION: &str = "0.2.0";
pub(crate) const DEMO_RELEASE_NOTES: &str =
    "Ed25519 + SHA-256 loopback demo (relaunches current binary)";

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

    fn has_staged(&self) -> bool {
        self.staged_artifact
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn install(&self) -> Result<(), String> {
        let staged = self
            .staged_artifact
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "no staged update artifact found on disk".to_owned())?;
        let verify = || -> Result<(), String> {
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
            if sha256_checksum(&bytes) != staged.checksum {
                return Err("staged update artifact SHA-256 verification failed".to_owned());
            }
            Ok(())
        };
        if let Err(err) = verify() {
            *self
                .staged_artifact
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            return Err(err);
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
            if let Some(err_msg) = self.poll_service(tx) {
                return err_msg;
            }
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

    /// Applies a settled `Answer::Installed` from `UpdaterService`, surfacing verification/install
    /// errors in the update banner and releasing any approved quit latch so the user can retry.
    pub(crate) fn handle_install_answer(
        &mut self,
        result: Result<(), String>,
        tx: &mut Tx,
    ) -> Option<String> {
        match result {
            Ok(()) => None,
            Err(why) => {
                tx.cancel_quit();
                if why == "Update cancelled" {
                    self.on_quit_cancelled();
                    return Some("Update restart cancelled".to_owned());
                }
                self.state = UpdateDemoState::Error(why.clone());
                Some(format!("Update install failed: {why}"))
            }
        }
    }

    pub(crate) fn poll_service(&mut self, tx: &mut Tx) -> Option<String> {
        let mut install_error: Option<String> = None;
        let mut handoff_relaunch = false;
        let mut handoff_quit = false;
        let mut view_snap: Option<(View, Option<(u64, u64, &'static str)>, bool)> = None;

        if let Some(svc) = &mut self.service {
            let _ = svc.poll();
            let mut still_checking = Vec::with_capacity(self.pending_checks.len());
            for t in self.pending_checks.drain(..) {
                match svc.take_answer(t) {
                    Some(rune_update::service::Answer::Checked(View::Error(msg))) => {
                        install_error = Some(format!("Update check failed: {msg}"));
                    }
                    Some(_) => {}
                    None => still_checking.push(t),
                }
            }
            self.pending_checks = still_checking;

            let mut still_installing = Vec::with_capacity(self.pending_installs.len());
            let mut settled_installs = Vec::new();
            for t in self.pending_installs.drain(..) {
                match svc.take_answer(t) {
                    Some(rune_update::service::Answer::Installed(res)) => {
                        settled_installs.push(res);
                    }
                    Some(_) => {}
                    None => still_installing.push(t),
                }
            }
            self.pending_installs = still_installing;

            let snap = svc.snapshot().clone();
            let prog = snap
                .progress
                .map(|p| (p.downloaded, p.total, p.step.as_str()));
            let is_handoff = svc.handoff_quit();
            view_snap = Some((snap.state, prog, is_handoff));
            if svc.take_handoff_quit() {
                handoff_quit = true;
                handoff_relaunch = svc.relaunches();
            }

            for res in settled_installs {
                if let Some(msg) = self.handle_install_answer(res, tx) {
                    install_error = Some(msg);
                }
            }
        }

        if let Some((view, prog, is_handoff)) = view_snap
            && !matches!(self.state, UpdateDemoState::Error(_))
        {
            match view {
                View::Checking => self.state = UpdateDemoState::Checking,
                View::Downloading(ver) => {
                    let (downloaded, total, step) = prog.unwrap_or((0, 48 * 1024, "downloading"));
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
                    if is_handoff {
                        self.state = UpdateDemoState::Installing { version: ver };
                    } else {
                        self.state = UpdateDemoState::AwaitingQuit {
                            version: ver,
                            notes: DEMO_RELEASE_NOTES.to_owned(),
                        };
                    }
                }
                View::Error(msg) => {
                    tx.cancel_quit();
                    install_error = Some(format!("Update failed: {msg}"));
                    self.state = UpdateDemoState::Error(msg);
                }
                _ => {}
            }
        }
        if handoff_quit {
            if handoff_relaunch {
                tx.relaunch();
            } else {
                tx.quit();
            }
        }
        install_error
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
                    if let Some(msg) = s.updater.poll_service(tx) {
                        s.status = msg;
                    }
                });
            });
        });

        let wake_handle = handle;
        let waker: Waker = Arc::new(move || {
            wake_handle.update(|s: &mut Workspace, tx: &mut Tx| {
                if let Some(msg) = s.updater.poll_service(tx) {
                    s.status = msg;
                }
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
