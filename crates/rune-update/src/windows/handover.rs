//! Reversible per-version Windows placement handle ([`PendingVersion`]), live window-preserving
//! handover runner (`RestartStyle::Handover`), and swap-free standard install for versioned
//! Windows layouts.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rune_core::handoff::{READY_DIR_ENV, without_relaunch_drops};
use rune_core::handover::{
    HANDOVER_PIPE_ENV, HandoverEnvelope, HandoverPipe, HandoverPipeServer, HandoverWindow,
    SIGNAL_ABORT, SIGNAL_MAIN, SIGNAL_PROMOTE, SIGNAL_PROMOTED_ACK, SIGNAL_READY, encode_envelope,
};

use crate::platform::LastApplyFailure;
use crate::store::{ApplyFailureKind, InstalledRelease};
use crate::tx::InstallLock;

use super::versioned::{self, VersionedLayout};
use super::{Staged, WindowsPlatform, bundle, plain, receipt};

const DETACHED_PROCESS: u32 = 0x0000_0008;
/// Bounded wait for the replacement's post-promotion acknowledgement byte (`'K'`).
const PROMOTE_ACK_TIMEOUT: Duration = Duration::from_millis(250);

/// An uncommitted version folder placed at `<root>\versions\<slot>` while holding [`InstallLock`].
///
/// `<root>\current` stays pointed at the previous version until [`Self::commit`] succeeds. Dropping
/// a `PendingVersion` without committing performs a best-effort rollback that removes the
/// uncommitted version folder and leaves `<root>\current` untouched.
pub struct PendingVersion<'a> {
    platform: &'a WindowsPlatform,
    layout: &'a VersionedLayout,
    staged: Staged,
    placed: Option<(String, PathBuf)>,
    _lock: InstallLock,
}

impl<'a> PendingVersion<'a> {
    pub(super) fn begin(
        platform: &'a WindowsPlatform,
        layout: &'a VersionedLayout,
    ) -> Result<Self, (ApplyFailureKind, String)> {
        let staged = platform
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| {
                (
                    ApplyFailureKind::MechanismBlocked,
                    "No staged update ready to install.".to_owned(),
                )
            })?;
        platform
            .verify_staged_channel(&staged)
            .map_err(|e| (ApplyFailureKind::VerificationFailed, e))?;
        if let Err(msg) = platform.verify_quick_inner(
            &staged.dir,
            staged.had_companion_dll,
            staged.verified_stamp.as_ref(),
        ) {
            clear_staged_artifacts(platform, &staged.dir);
            return Err((ApplyFailureKind::VerificationFailed, msg));
        }
        let lock = InstallLock::acquire(layout.root(), false)
            .map_err(|e| (ApplyFailureKind::MechanismBlocked, e.to_string()))?;
        let (slot, dir) = versioned::place_staged_version(
            layout,
            &staged.dir,
            &staged.version,
            &staged.sha256,
        )
        .map_err(|e| (ApplyFailureKind::MechanismBlocked, e))?;
        Ok(Self {
            platform,
            layout,
            staged,
            placed: Some((slot, dir)),
            _lock: lock,
        })
    }

    /// Folder name of the newly placed version under `<root>\versions\`.
    pub fn slot(&self) -> &str {
        self.placed.as_ref().map_or("", |(s, _)| s.as_str())
    }

    /// Full path to `<root>\versions\<slot>`.
    pub fn version_dir(&self) -> &Path {
        self.placed
            .as_ref()
            .map_or_else(|| self.layout.versions_dir(), |(_, p)| p.as_path())
    }

    /// Version string of the newly placed bundle.
    pub fn version(&self) -> &str {
        &self.staged.version
    }

    /// SHA-256 digest of the newly placed bundle.
    pub fn sha256(&self) -> &str {
        &self.staged.sha256
    }

    /// Atomically switches `<root>\current` to this version, records the installed receipt in the
    /// store, clears staged artifacts, and releases [`InstallLock`].
    ///
    /// If writing `<root>\current` fails, the uncommitted folder is retained for rollback on drop
    /// and `<root>\current` remains unchanged.
    pub fn commit(mut self) -> Result<PathBuf, String> {
        let Some((slot, dir)) = self.placed.as_ref().cloned() else {
            return Err("pending version was already finalized".to_owned());
        };
        versioned::write_current_atomic(self.layout.root(), &slot)?;
        self.placed = None;
        record_installed_version(self.platform, &dir, &self.staged);
        clear_staged_artifacts(self.platform, &self.staged.dir);
        Ok(dir)
    }

    /// Leaves `<root>\current` untouched, retires the uncommitted `<root>\versions\<slot>` folder,
    /// clears staged artifacts, and releases [`InstallLock`].
    pub fn rollback(mut self) -> Result<(), String> {
        let Some((_slot, dir)) = self.placed.take() else {
            return Ok(());
        };
        let res =
            versioned::retire_version_dir(&dir, self.layout.versions_dir(), self.layout.exe_name());
        clear_staged_artifacts(self.platform, &self.staged.dir);
        res
    }
}

impl Drop for PendingVersion<'_> {
    fn drop(&mut self) {
        if let Some((_slot, dir)) = self.placed.take() {
            if let Err(err) = versioned::retire_version_dir(
                &dir,
                self.layout.versions_dir(),
                self.layout.exe_name(),
            ) {
                super::log(&format!(
                    "updater: uncommitted version folder {} left for next sweep: {err}",
                    dir.display()
                ));
            }
            clear_staged_artifacts(self.platform, &self.staged.dir);
        }
    }
}

fn record_installed_version(platform: &WindowsPlatform, version_dir: &Path, staged: &Staged) {
    let digest = platform.engine.digest_provider().as_ref();
    let bundle_id = bundle::identify_with(
        version_dir,
        &platform.exe_name,
        platform.config.companion_dll.as_deref(),
        digest,
    )
    .ok();
    let rel_val = bundle_id.and_then(|id| {
        receipt::Release {
            version: staged.version.clone(),
            sha256: staged.sha256.clone(),
            bundle: id,
            dir: None,
            channel: staged.channel.clone(),
        }
        .to_json_value()
        .ok()
    });
    let version = staged.version.clone();
    let sha256 = staged.sha256.clone();
    platform
        .store
        .modify(&mut |data| {
            if let Some(ref val) = rel_val {
                data.installed_bundle = Some(val.clone());
            }
            data.clear_failed_apply_on_install();
            data.installed_release = Some(InstalledRelease {
                version: version.clone(),
                sha256: sha256.clone(),
                sequence: data.installed_release.as_ref().and_then(|i| i.sequence),
            });
            true
        })
        .ok();
}

fn clear_staged_artifacts(platform: &WindowsPlatform, staged_dir: &Path) {
    if let Ok(mut slot) = platform.staged.lock() {
        *slot = None;
    }
    receipt::clear_stage(&platform.root, platform.store.as_ref());
    if staged_dir.exists() {
        plain::retire_retrying(staged_dir, Some(&platform.exe_name)).ok();
    }
}

struct HostAbortGuard {
    active: bool,
}

impl HostAbortGuard {
    fn armed() -> Self {
        Self { active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for HostAbortGuard {
    fn drop(&mut self) {
        if self.active {
            rune_core::handover::abort_host();
        }
    }
}

/// Swap-free standard restart (or `install_on_quit` when `relaunch == false`) for a versioned
/// Windows layout, preserving `<root>\<exe>` (the launcher) and `<root>\versions\`.
pub(super) fn install_versioned_standard(
    platform: &WindowsPlatform,
    layout: &VersionedLayout,
    relaunch: bool,
) -> Result<Option<Child>, String> {
    let staged = platform
        .staged
        .lock()
        .ok()
        .and_then(|s| s.clone())
        .ok_or_else(|| "No staged update ready to install.".to_owned())?;
    let digest = platform.engine.digest_provider().as_ref();
    if let Some(cur_dir) = layout.current_dir()
        && receipt::at_with_digest(
            &cur_dir,
            &platform.exe_name,
            platform.config.companion_dll.as_deref(),
            platform.store.as_ref(),
            digest,
        )
        .is_some_and(|r| r.version == staged.version && r.sha256 == staged.sha256)
    {
        return Ok(None);
    }
    let prev_slot = layout.current_slot();
    let pending = match PendingVersion::begin(platform, layout) {
        Ok(p) => p,
        Err((kind, msg)) => {
            record_failure(platform, staged.version, staged.sha256, kind, msg.clone());
            return Err(msg);
        }
    };
    let version = pending.version().to_owned();
    let sha256 = pending.sha256().to_owned();
    let new_dir = match pending.commit() {
        Ok(dir) => dir,
        Err(msg) => {
            record_failure(
                platform,
                version,
                sha256,
                ApplyFailureKind::MechanismBlocked,
                msg.clone(),
            );
            return Err(msg);
        }
    };
    if !relaunch {
        return Ok(None);
    }
    let exe = new_dir.join(&platform.exe_name);
    match spawn_versioned_child(&exe, layout, &platform.relaunch_args, None) {
        Ok(child) => Ok(Some(child)),
        Err(err) => {
            if let Some(prev) = prev_slot.as_deref() {
                versioned::write_current_atomic(layout.root(), prev).ok();
            }
            let msg = format!("could not launch updated version {}: {err}", exe.display());
            record_failure(
                platform,
                version,
                sha256,
                ApplyFailureKind::MechanismBlocked,
                msg.clone(),
            );
            Err(msg)
        }
    }
}

/// Runs a live, window-preserving handover when running from an opt-in versioned layout and
/// `rune-host` reports a single eligible window; otherwise falls back to standard restart.
pub(super) fn run_handover(
    platform: &WindowsPlatform,
    state: &[u8],
    click_epoch_us: Option<u64>,
) -> Result<(), String> {
    let Some(ref layout) = platform.versioned else {
        platform.hooks.on_log(
            false,
            "live handover requires a versioned Windows install layout; falling back to standard restart",
        );
        return platform.hand_off_child_at(true, click_epoch_us).map(|_| ());
    };
    let Some(window) = rune_core::handover::prepare_host() else {
        platform.hooks.on_log(
            false,
            "live handover unavailable for current window state; falling back to standard restart",
        );
        return install_versioned_standard(platform, layout, true).map(|_| ());
    };
    run_handover_with_window(
        platform,
        layout,
        window,
        state,
        &platform.relaunch_args,
        platform.config.effective_handover_timeout(),
    )
}

/// Core live-handover execution against an already-captured (and input-frozen) `window`.
pub(super) fn run_handover_with_window(
    platform: &WindowsPlatform,
    layout: &VersionedLayout,
    window: HandoverWindow,
    state: &[u8],
    args: &[OsString],
    timeout: Duration,
) -> Result<(), String> {
    let mut abort_guard = HostAbortGuard::armed();
    rune_core::marks::mark("update.handover.start");

    let envelope = HandoverEnvelope {
        old_pid: std::process::id(),
        window,
        state: state.to_vec(),
    };
    let wire = encode_envelope(&envelope)?;

    let staged_id = platform
        .staged
        .lock()
        .ok()
        .and_then(|s| s.as_ref().map(|st| (st.version.clone(), st.sha256.clone())));

    let pending = match PendingVersion::begin(platform, layout) {
        Ok(p) => p,
        Err((kind, msg)) => {
            if let Some((version, sha256)) = staged_id {
                record_failure(platform, version, sha256, kind, msg.clone());
            }
            return Err(msg);
        }
    };
    let version = pending.version().to_owned();
    let sha256 = pending.sha256().to_owned();
    rune_core::marks::mark("update.handover.swapped");

    let server = match HandoverPipeServer::create() {
        Ok(s) => s,
        Err(err) => {
            let reason = format!("could not create handover pipe: {err}");
            return Err(rollback_and_record(
                platform,
                pending,
                version,
                sha256,
                ApplyFailureKind::MechanismBlocked,
                reason,
            ));
        }
    };

    let exe = pending.version_dir().join(&platform.exe_name);
    let mut child = match spawn_versioned_child(&exe, layout, args, Some(server.name())) {
        Ok(c) => c,
        Err(err) => {
            let reason = format!("could not launch handover replacement: {err}");
            return Err(rollback_and_record(
                platform,
                pending,
                version,
                sha256,
                ApplyFailureKind::MechanismBlocked,
                reason,
            ));
        }
    };
    rune_core::marks::mark("update.handover.spawned");

    let pipe = match await_replacement_ready(server, &child, &wire, timeout) {
        Ok(pipe) => pipe,
        Err((maybe_pipe, reason)) => {
            if let Some(pipe) = maybe_pipe {
                pipe.write_all_timeout(&[SIGNAL_ABORT], None, Duration::from_millis(50))
                    .ok();
            }
            terminate_and_wait(&mut child);
            return Err(rollback_and_record(
                platform,
                pending,
                version,
                sha256,
                ApplyFailureKind::ReplacementCrashed,
                reason,
            ));
        }
    };
    rune_core::marks::mark("update.handover.ready");

    if let Err(err) = pending.commit() {
        pipe.write_all_timeout(&[SIGNAL_ABORT], None, Duration::from_millis(50))
            .ok();
        drop(pipe);
        terminate_and_wait(&mut child);
        let reason = format!("could not switch active version pointer: {err}");
        record_failure(
            platform,
            version,
            sha256,
            ApplyFailureKind::MechanismBlocked,
            reason.clone(),
        );
        return Err(reason);
    }

    rune_core::handover::yield_activation_to_child(child.id() as i32, window.was_active);
    if pipe
        .write_all_timeout(&[SIGNAL_PROMOTE], Some(&child), PROMOTE_ACK_TIMEOUT)
        .is_ok()
    {
        let mut ack = [0u8; 1];
        pipe.read_exact_timeout(&mut ack, Some(&child), PROMOTE_ACK_TIMEOUT)
            .ok();
        let _ = ack[0] == SIGNAL_PROMOTED_ACK;
    }
    drop(pipe);
    // Keep input frozen on the outgoing window for the brief moment until this process quits.
    abort_guard.disarm();
    rune_core::marks::mark("update.handover.complete");
    Ok(())
}

fn await_replacement_ready(
    server: HandoverPipeServer,
    child: &Child,
    wire: &[u8],
    timeout: Duration,
) -> Result<HandoverPipe, (Option<HandoverPipe>, String)> {
    let start = rune_core::time::now();
    let remaining = || timeout.saturating_sub(rune_core::time::now().saturating_duration_since(start));

    let pipe = server
        .accept(Some(child), remaining())
        .map_err(|e| (None, format!("handover replacement did not connect: {e}")))?;

    if let Err(e) = pipe.write_all_timeout(wire, Some(child), remaining()) {
        return Err((Some(pipe), format!("failed to send handover state: {e}")));
    }

    let mut byte = [0u8; 1];
    if let Err(e) = pipe.read_exact_timeout(&mut byte, Some(child), remaining()) {
        return Err((
            Some(pipe),
            format!("handover replacement did not enter main: {e}"),
        ));
    }
    if byte[0] != SIGNAL_MAIN {
        return Err((
            Some(pipe),
            format!("unexpected handover main byte: {:#04x}", byte[0]),
        ));
    }

    if let Err(e) = pipe.read_exact_timeout(&mut byte, Some(child), remaining()) {
        return Err((
            Some(pipe),
            format!("handover replacement did not present first frame: {e}"),
        ));
    }
    if byte[0] != SIGNAL_READY {
        return Err((
            Some(pipe),
            format!("unexpected handover ready byte: {:#04x}", byte[0]),
        ));
    }

    Ok(pipe)
}

fn spawn_versioned_child(
    exe: &Path,
    layout: &VersionedLayout,
    args: &[OsString],
    pipe_name: Option<&str>,
) -> std::io::Result<Child> {
    let cwd = versioned::safe_spawn_cwd(layout);
    let mut cmd = Command::new(exe);
    cmd.args(without_relaunch_drops(args.to_vec()))
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS)
        .env("RUNE_UPDATE_PREV_PID", std::process::id().to_string())
        .env_remove(READY_DIR_ENV);
    if let Some(name) = pipe_name {
        cmd.env(HANDOVER_PIPE_ENV, name);
    } else {
        cmd.env_remove(HANDOVER_PIPE_ENV);
    }
    crate::apply::set_telemetry_env(&mut cmd, None, None);
    cmd.spawn()
}

fn terminate_and_wait(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    child.kill().ok();
    child.wait().ok();
}

fn rollback_and_record(
    platform: &WindowsPlatform,
    pending: PendingVersion<'_>,
    version: String,
    sha256: String,
    kind: ApplyFailureKind,
    reason: String,
) -> String {
    // `<root>\current` was never modified, so a transient folder-cleanup hold only leaves the
    // unused folder for `sweep_old_versions` and does not compromise the running install.
    if let Err(rb_err) = pending.rollback() {
        platform.hooks.on_log(
            true,
            &format!("handover aborted; unused version folder left for next sweep: {rb_err}"),
        );
    }
    record_failure(platform, version, sha256, kind, reason.clone());
    reason
}

fn record_failure(
    platform: &WindowsPlatform,
    version: String,
    sha256: String,
    kind: ApplyFailureKind,
    message: String,
) {
    if let Ok(mut slot) = platform.last_install_failure.lock() {
        *slot = Some(LastApplyFailure {
            version,
            digest: Some(sha256),
            kind,
            message,
        });
    }
}

#[cfg(test)]
#[path = "handover_tests.rs"]
mod tests;
