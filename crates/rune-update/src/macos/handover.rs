//! Reversible macOS `.app` bundle swap handle ([`PendingSwap`]) and live, window-preserving
//! update handover runner (`RestartStyle::Handover`).

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::path::Path;
use std::time::Duration;

use rune_core::handoff::without_relaunch_drops;
use rune_core::handover::{
    HandoverEnvelope, HandoverWindow, SIGNAL_ABORT, SIGNAL_PROMOTE, SIGNAL_PROMOTED_ACK,
    encode_envelope, read_exact_timeout, write_all_timeout,
};

use crate::platform::LastApplyFailure;
use crate::store::ApplyFailureKind;
use crate::tx::SwapHandle;
use crate::tx::macos::{self as tx_mac, DestDirLock};

use super::spawn::{
    SpawnPlan, relocate_away_from_reserved_fds, spawn_direct_with_handover, terminate_and_reap,
    wait_for_first_frame, wait_for_main,
};
use super::{MacPlatform, Staged, bundle, receipt};

/// Bounded wait for the replacement's post-promotion acknowledgement byte (`'K'`) before the
/// outgoing process exits, keeping the outgoing app alive while cooperative activation settles.
const PROMOTE_ACK_TIMEOUT: Duration = Duration::from_millis(250);

/// An uncommitted, atomically swapped macOS `.app` bundle holding [`DestDirLock`] until
/// [`Self::commit`] or [`Self::rollback`] is called.
///
/// Dropping a `PendingSwap` without committing performs a best-effort atomic rollback so an early
/// return or panic never leaves an unverified replacement in place.
pub struct PendingSwap<'a> {
    platform: &'a MacPlatform,
    staged: Staged,
    swap: Option<SwapHandle>,
    _lock: DestDirLock,
}

impl<'a> PendingSwap<'a> {
    pub(super) fn begin(
        platform: &'a MacPlatform,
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
        if let Err(e) = platform.verify_staged(&staged, platform.check_gatekeeper()) {
            let msg = e.to_string();
            clear_staged_artifacts(platform, &staged.dir);
            return Err((ApplyFailureKind::VerificationFailed, msg));
        }
        let lock = DestDirLock::acquire(&platform.bundle.path, false)
            .map_err(|e| (ApplyFailureKind::MechanismBlocked, e.to_string()))?;
        let swap = bundle::swap_atomic_typed(&staged.app, &platform.bundle.path)?;
        Ok(Self {
            platform,
            staged,
            swap: Some(swap),
            _lock: lock,
        })
    }

    /// Path of the live `.app` bundle (currently holding the newly swapped version).
    pub fn live_path(&self) -> &Path {
        &self.platform.bundle.path
    }

    /// Path of the displaced previous `.app` bundle retained until [`Self::commit`] or
    /// [`Self::rollback`], if one exists.
    pub fn backup_path(&self) -> Option<&Path> {
        self.swap
            .as_ref()
            .map(|s| s.backup_path.as_path())
            .filter(|p| !p.as_os_str().is_empty())
    }

    /// Version string of the newly swapped bundle.
    pub fn version(&self) -> &str {
        &self.staged.version
    }

    /// SHA-256 digest of the newly swapped bundle.
    pub fn sha256(&self) -> &str {
        &self.staged.sha256
    }

    /// Finalizes the swap: removes the displaced previous bundle, refreshes Launch Services,
    /// writes `installed-bundle.json`, updates the store, clears the staged workspace, and
    /// releases [`DestDirLock`].
    pub fn commit(mut self) -> Result<(), String> {
        let Some(swap) = self.swap.take() else {
            return Ok(());
        };
        let res = tx_mac::commit(&swap).map_err(|e| e.to_string());
        // `live_path` already holds the swapped replacement; only backup cleanup can fail above.
        clear_staged_artifacts(self.platform, &self.staged.dir);
        receipt::write_installed_receipt(
            &self.platform.updates_dir,
            &self.platform.bundle.path.join(&self.platform.exe_rel),
            &self.staged.version,
            &self.staged.sha256,
        );
        receipt::record_installed_in_store(
            self.platform.store.as_ref(),
            self.staged.version.clone(),
            self.staged.sha256.clone(),
        );
        res
    }

    /// Atomically restores the displaced previous `.app` bundle, removes the rejected replacement
    /// and staged workspace, and releases [`DestDirLock`].
    pub fn rollback(mut self) -> Result<(), String> {
        let Some(swap) = self.swap.take() else {
            return Ok(());
        };
        let res = bundle::rollback_swap(&swap);
        clear_staged_artifacts(self.platform, &self.staged.dir);
        res
    }
}

impl Drop for PendingSwap<'_> {
    fn drop(&mut self) {
        if let Some(swap) = self.swap.take() {
            if let Err(err) = bundle::rollback_swap(&swap) {
                eprintln!("updater: failed to roll back uncommitted bundle swap on drop: {err}");
            }
            clear_staged_artifacts(self.platform, &self.staged.dir);
        }
    }
}

fn clear_staged_artifacts(platform: &MacPlatform, staged_dir: &Path) {
    if let Ok(mut slot) = platform.staged.lock() {
        *slot = None;
    }
    receipt::clear_staged_receipt(&platform.updates_dir);
    std::fs::remove_dir_all(staged_dir).ok();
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

/// Blocks a background caller until the single eligible outgoing window is on the active Space,
/// woken by `NSWorkspaceActiveSpaceDidChangeNotification` with zero polling.
///
/// Returns immediately when called on the main thread so AppKit cannot deadlock.
pub(super) fn wait_for_active_space_if_needed(hooks: &dyn crate::hooks::UpdateHooks) {
    if !rune_core::handover::is_window_on_inactive_space() {
        return;
    }
    if rune_objc::foundation::NSThread::is_main_thread() {
        hooks.on_log(
            false,
            "handover window is on an inactive Space, but install() ran on the main thread; proceeding without blocking",
        );
        return;
    }
    hooks.on_log(
        false,
        "handover deferred: window is on an inactive Space; waiting until it becomes active",
    );
    while rune_core::handover::is_window_on_inactive_space() {
        let (tx, rx) = std::sync::mpsc::channel();
        rune_core::handover::watch_active_space(Some(Box::new(move || {
            tx.send(()).ok();
        })));
        if rx.recv().is_err() {
            break;
        }
    }
    rune_core::handover::watch_active_space(None);
}

/// Runs a live, window-preserving handover when `rune-host` reports a single eligible window, or
/// falls back seamlessly to the standard `--apply-update` restart otherwise.
pub(super) fn run_handover(
    platform: &MacPlatform,
    state: &[u8],
    click_epoch_us: Option<u64>,
) -> Result<(), String> {
    let Some(window) = rune_core::handover::prepare_host() else {
        platform.hooks.on_log(
            false,
            "live handover unavailable for current window state; falling back to standard restart",
        );
        return platform.hand_off_at(true, click_epoch_us);
    };
    let args: Vec<OsString> = without_relaunch_drops(std::env::args_os().skip(1).collect())
        .into_iter()
        .filter(|a| !a.to_str().is_some_and(|s| s.starts_with("-psn_")))
        .collect();
    run_handover_with_window(
        platform,
        window,
        state,
        &args,
        platform.config.effective_handover_timeout(),
    )
}

/// Core live-handover execution against an already-captured (and input-frozen) `window`.
pub(super) fn run_handover_with_window(
    platform: &MacPlatform,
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

    let pending = match PendingSwap::begin(platform) {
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

    let (parent_sock, child_sock) = match create_handover_socketpair() {
        Ok(pair) => pair,
        Err(err) => {
            let reason = format!("could not create handover channel: {err}");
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

    let plan = SpawnPlan {
        dest: &platform.bundle.path,
        exe_rel: &platform.exe_rel,
        args,
        wait_pid: std::process::id(),
        no_activate: false,
        warmed: false,
        legacy_env_prefix: platform.config.legacy_env_prefix.as_deref(),
        main_timeout: timeout,
        first_frame_timeout: timeout,
    };
    let (mut child, mut ready_pipe) =
        match spawn_direct_with_handover(&plan, Some(child_sock.as_raw_fd())) {
            Ok(spawned) => spawned,
            Err(err) => {
                drop(child_sock);
                drop(parent_sock);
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
    drop(child_sock);
    rune_core::marks::mark("update.handover.spawned");

    let launch_res = write_all_timeout(parent_sock.as_raw_fd(), &wire, timeout)
        .map_err(|e| format!("failed to send handover state: {e}"))
        .and_then(|()| wait_for_main(&mut child, &mut ready_pipe))
        .and_then(|()| wait_for_first_frame(&mut child, &mut ready_pipe));

    if let Err(reason) = launch_res {
        write_all_timeout(
            parent_sock.as_raw_fd(),
            &[SIGNAL_ABORT],
            Duration::from_millis(50),
        )
        .ok();
        drop(parent_sock);
        drop(ready_pipe);
        if !child.reaped && !terminate_and_reap(&mut child) {
            platform.hooks.on_log(
                true,
                &format!(
                    "handover replacement pid {} did not confirm termination after SIGKILL",
                    child.pid
                ),
            );
        }
        return Err(rollback_and_record(
            platform,
            pending,
            version,
            sha256,
            ApplyFailureKind::ReplacementCrashed,
            reason,
        ));
    }

    drop(ready_pipe);
    rune_core::marks::mark("update.handover.ready");

    if let Err(err) = pending.commit() {
        platform.hooks.on_log(
            true,
            &format!("handover succeeded, but cleaning up displaced bundle failed: {err}"),
        );
    }

    rune_core::handover::yield_activation_to_child(child.pid, window.was_active);
    if write_all_timeout(
        parent_sock.as_raw_fd(),
        &[SIGNAL_PROMOTE],
        PROMOTE_ACK_TIMEOUT,
    )
    .is_ok()
    {
        let mut ack = [0u8; 1];
        read_exact_timeout(parent_sock.as_raw_fd(), &mut ack, PROMOTE_ACK_TIMEOUT).ok();
        let _ = ack[0] == SIGNAL_PROMOTED_ACK;
    }
    drop(parent_sock);
    // Keep input frozen on the outgoing window for the brief moment until this process quits.
    abort_guard.disarm();
    rune_core::marks::mark("update.handover.complete");
    Ok(())
}

fn rollback_and_record(
    platform: &MacPlatform,
    pending: PendingSwap<'_>,
    version: String,
    sha256: String,
    kind: ApplyFailureKind,
    reason: String,
) -> String {
    match pending.rollback() {
        Ok(()) => {
            record_failure(platform, version, sha256, kind, reason.clone());
            reason
        }
        Err(rb_err) => {
            let combined = format!("{reason}; rollback also failed: {rb_err}");
            record_failure(
                platform,
                version,
                sha256,
                ApplyFailureKind::RollbackFailed,
                combined.clone(),
            );
            combined
        }
    }
}

fn record_failure(
    platform: &MacPlatform,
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

fn create_handover_socketpair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array for `socketpair(2)`.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `socketpair(2)` returned two newly owned descriptors.
    let (parent, child) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [parent.as_raw_fd(), child.as_raw_fd()] {
        // SAFETY: `fd` is an open socket descriptor owned by this function.
        unsafe {
            if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
            let one: libc::c_int = 1;
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&raw const one).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    let parent = relocate_away_from_reserved_fds(parent)?;
    let child = relocate_away_from_reserved_fds(child)?;
    // SAFETY: `parent` is an open socket descriptor; `O_NONBLOCK` enables bounded `poll` I/O.
    let ok = unsafe {
        let flags = libc::fcntl(parent.as_raw_fd(), libc::F_GETFL);
        flags >= 0 && libc::fcntl(parent.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    Ok((parent, child))
}
