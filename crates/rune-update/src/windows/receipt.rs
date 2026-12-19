//! Windows staged/installed bundle receipts, legacy v1 `rune.stagedBundle` promotion into full
//! companion-DLL `rune.installedBundle`, dual-read `apply-error.json` + legacy `apply-failed.json`,
//! and microsecond-stamped `apply.log` tracing.

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rune_core::time::{Instant, now};

use crate::crypto::{DigestProvider, ShaDigestProvider};
use crate::store::{InstalledRelease, UpdateStore};

use super::beside;
use super::bundle::{self, BundleId};

/// Canonical `v2` Windows helper apply-error filename inside `updates/`.
pub const APPLY_ERROR_FILE: &str = "apply-error.json";
/// Legacy `v1` Windows helper apply-error filename dual-read for mixed-version upgrades (`R-12`).
pub const LEGACY_APPLY_FAILED_FILE: &str = "apply-failed.json";

/// Persisted bundle receipt stored in [`crate::store::StoreData::staged_bundle`] /
/// [`crate::store::StoreData::installed_bundle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub sha256: String,
    pub bundle: BundleId,
    /// Sibling folder name beside `root` (e.g. `.MyApp.ready-<sha>-<pid>-<seq>`).
    pub dir: Option<String>,
    pub channel: Option<String>,
}

impl Release {
    /// Serializes this receipt into an owned [`rune_json::Value`].
    pub fn to_json_value(&self) -> Result<rune_json::Value, String> {
        crate::json::to_value(self)
    }

    /// Parses a [`Release`] receipt from a [`rune_json::Value`].
    pub fn from_json_value(value: &rune_json::Value) -> Result<Self, String> {
        crate::json::from_value(value)
    }

    /// Returns `true` when this receipt is compatible with `active_channel` (accepting legacy
    /// receipts with `channel: None` and refusing any receipt tagged for a different channel).
    pub fn matches_channel(&self, active_channel: &str) -> bool {
        match self.channel.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => true,
            Some(ch) => ch == active_channel.trim(),
        }
    }

    /// Returns the staged directory path beside `root`, validating any recorded sibling name.
    pub fn staged_path(&self, root: &Path) -> PathBuf {
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let base = format!(".{name}.ready-{}", self.sha256);
        if let Some(dir) = self.dir.as_deref()
            && dir
                .strip_prefix(base.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
            && !dir.contains(['/', '\\', '\0', ':'])
            && !dir.contains("..")
        {
            return root.parent().unwrap_or(root).join(dir);
        }
        beside(root, &format!("ready-{}", self.sha256))
    }

    pub fn staged_dir_name(&self, root: &Path) -> Option<String> {
        self.staged_path(root)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    }
}

/// Persisted Windows `apply-error.json` / `apply-failed.json` receipt (`v1 <-> v2`-compatible).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplyFailure {
    pub version: String,
    pub digest: Option<String>,
    pub kind: crate::store::ApplyFailureKind,
    pub error: String,
}

/// Reads the staged bundle receipt from `store`.
pub fn staged(store: &dyn UpdateStore) -> Option<Release> {
    let val = store.load().ok()?.staged_bundle?;
    Release::from_json_value(&val).ok()
}

/// Reads the installed bundle receipt from `store`.
pub fn installed(store: &dyn UpdateStore) -> Option<Release> {
    let val = store.load().ok()?.installed_bundle?;
    Release::from_json_value(&val).ok()
}

struct StageLockGuard {
    #[cfg(feature = "win-install")]
    _file: std::fs::File,
    #[cfg(not(feature = "win-install"))]
    _lock: crate::tx::InstallLock,
}

/// Acquires the shared exclusive cross-process `.{folder}.stage.lock` beside `root` so store
/// updates and on-disk `.<folder>.stage-receipt.json` writes/conditional clears serialize cleanly
/// without TOCTOU races.
fn acquire_stage_lock(root: &Path) -> Option<StageLockGuard> {
    #[cfg(feature = "win-install")]
    {
        crate::win_install::ready::lock_stage_receipt(root).map(|_file| StageLockGuard { _file })
    }
    #[cfg(not(feature = "win-install"))]
    {
        let parent = root.parent()?;
        let folder = root.file_name()?.to_string_lossy();
        if folder.is_empty() {
            return None;
        }
        crate::tx::InstallLock::acquire_in_dir(parent, &format!(".{folder}.stage.lock"), true)
            .ok()
            .map(|_lock| StageLockGuard { _lock })
    }
}

/// Clears the staged bundle receipt in `store` and its matching on-disk `.<folder>.stage-receipt.json`
/// under the shared exclusive `.{folder}.stage.lock`, only when the recorded stage directory matches
/// `only_if_dir` (ASCII case-insensitive).
pub fn clear_stage_if_dir(root: &Path, store: &dyn UpdateStore, only_if_dir: &str) {
    let Some(_lock) = acquire_stage_lock(root) else {
        return;
    };
    store
        .modify(&mut |data| {
            let matches = data
                .staged_bundle
                .as_ref()
                .and_then(|val| Release::from_json_value(val).ok())
                .and_then(|rel| rel.staged_dir_name(root))
                .is_some_and(|dir| dir.eq_ignore_ascii_case(only_if_dir));
            if matches {
                data.staged_bundle = None;
            }
            matches
        })
        .ok();
    #[cfg(feature = "win-install")]
    crate::win_install::ready::clear_stage_receipt_unlocked(root, Some(only_if_dir));
}

/// Clears the staged bundle receipt in `store` and its matching on-disk `.<folder>.stage-receipt.json`
/// under the shared exclusive `.{folder}.stage.lock`.
pub fn clear_stage(root: &Path, store: &dyn UpdateStore) {
    let Some(_lock) = acquire_stage_lock(root) else {
        return;
    };
    let mut prev_dir: Option<String> = None;
    store
        .modify(&mut |data| {
            prev_dir = data
                .staged_bundle
                .as_ref()
                .and_then(|v| Release::from_json_value(v).ok())
                .and_then(|r| r.staged_dir_name(root));
            data.staged_bundle.take().is_some()
        })
        .ok();
    #[cfg(feature = "win-install")]
    if let Some(dir) = prev_dir.as_deref() {
        crate::win_install::ready::clear_stage_receipt_unlocked(root, Some(dir));
    }
    #[cfg(not(feature = "win-install"))]
    let _ = prev_dir;
}

/// Identifies `path`, acquires the shared `.{folder}.stage.lock`, writes the staged bundle receipt
/// to `store`, and writes the shared on-disk `.<folder>.stage-receipt.json` beside `root`.
pub fn stage(
    root: &Path,
    path: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    version: &str,
    sha256: &str,
    store: &dyn UpdateStore,
) -> Result<Release, String> {
    stage_with_channel(
        root,
        path,
        exe_name,
        companion_dll,
        version,
        sha256,
        None,
        store,
    )
}

/// Like [`stage`], also tagging both the store receipt and `.<folder>.stage-receipt.json` with
/// the feed `channel`.
#[allow(clippy::too_many_arguments)]
pub fn stage_with_channel(
    root: &Path,
    path: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    version: &str,
    sha256: &str,
    channel: Option<&str>,
    store: &dyn UpdateStore,
) -> Result<Release, String> {
    stage_with_channel_and_digest(
        root,
        path,
        exe_name,
        companion_dll,
        version,
        sha256,
        channel,
        store,
        &ShaDigestProvider,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stage_with_channel_and_digest(
    root: &Path,
    path: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    version: &str,
    sha256: &str,
    channel: Option<&str>,
    store: &dyn UpdateStore,
    digest: &dyn DigestProvider,
) -> Result<Release, String> {
    let id = bundle::identify_with(path, exe_name, companion_dll, digest)
        .map_err(|e| format!("could not identify staged bundle: {e}"))?;
    let dir = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let clean_channel = channel
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let rel = Release {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        bundle: id,
        dir: dir.clone(),
        channel: clean_channel.clone(),
    };
    let value = rel.to_json_value()
        .map_err(|e| format!("could not serialize staged receipt: {e}"))?;
    let mut prev_dir: Option<String> = None;
    {
        let _lock = acquire_stage_lock(root)
            .ok_or_else(|| format!("could not acquire stage lock for {}", root.display()))?;
        store
            .modify(&mut |data| {
                prev_dir = data
                    .staged_bundle
                    .as_ref()
                    .and_then(|v| Release::from_json_value(v).ok())
                    .and_then(|r| r.staged_dir_name(root));
                data.staged_bundle = Some(value.clone());
                true
            })
            .map_err(|e| format!("could not update updater store: {e}"))?;
        #[cfg(feature = "win-install")]
        if prev_dir.is_none() {
            prev_dir = crate::win_install::read_stage_receipt(root).map(|r| r.dir);
        }
        #[cfg(feature = "win-install")]
        if let Some(dir_name) = dir.as_deref() {
            crate::win_install::ready::write_stage_receipt_with_channel_unlocked(
                root,
                dir_name,
                version,
                clean_channel.as_deref(),
            );
        }
    }
    if let (Some(prev), Some(new_name)) = (prev_dir.as_deref(), dir.as_deref())
        && !prev.eq_ignore_ascii_case(new_name)
        && let Some(parent) = root.parent()
    {
        let folder = super::dir_name(root);
        let ready_prefix = format!(".{folder}.ready-");
        let self_pid = std::process::id();
        if let Some(rest) = super::strip_prefix_ci(prev, &ready_prefix)
            && let Some(pid) = displaced_ready_pid(rest)
            && (pid == self_pid || bundle::process_gone(pid))
        {
            super::plain::retire_retrying(&parent.join(prev), Some(exe_name)).ok();
        }
    }
    Ok(rel)
}

fn displaced_ready_pid(rest: &str) -> Option<u32> {
    let (sha, tail) = rest.split_once('-')?;
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let (pid_s, seq_s) = tail.split_once('-')?;
    let pid: u32 = pid_s.parse().ok()?;
    let _seq: u64 = seq_s.parse().ok()?;
    (pid != 0).then_some(pid)
}

/// Returns the verified staged directory path if `store`'s staged receipt matches `(version, sha256)`
/// and still matches the directory on disk.
pub fn staged_dir_if_matches(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    version: &str,
    sha256: &str,
    store: &dyn UpdateStore,
) -> Option<PathBuf> {
    staged_dir_if_matches_channel(root, exe_name, companion_dll, version, sha256, None, store)
}

/// Like [`staged_dir_if_matches`], also rejecting receipts whose `Some(ch)` mismatches
/// `active_channel`.
pub fn staged_dir_if_matches_channel(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    version: &str,
    sha256: &str,
    active_channel: Option<&str>,
    store: &dyn UpdateStore,
) -> Option<PathBuf> {
    staged_dir_if_matches_channel_with_digest(
        root,
        exe_name,
        companion_dll,
        version,
        sha256,
        active_channel,
        store,
        &ShaDigestProvider,
    )
}

pub(super) fn staged_dir_if_matches_channel_with_digest(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    version: &str,
    sha256: &str,
    active_channel: Option<&str>,
    store: &dyn UpdateStore,
    digest: &dyn DigestProvider,
) -> Option<PathBuf> {
    let r = staged(store)?;
    if r.version != version || r.sha256 != sha256 {
        return None;
    }
    if let Some(ch) = active_channel {
        if !r.matches_channel(ch) {
            return None;
        }
        #[cfg(feature = "win-install")]
        if crate::win_install::read_stage_receipt(root)
            .is_some_and(|disk| !disk.matches_channel(ch))
        {
            return None;
        }
    }
    let path = r.staged_path(root);
    bundle::matches_id_for_version_with(
        &path,
        exe_name,
        companion_dll,
        &r.bundle,
        &r.version,
        digest,
    )
    .then_some(path)
}

/// Promotes a verified staged receipt (`rune.stagedBundle`) to `rune.installedBundle` +
/// `rune.installedRelease` once that bundle is observed at `root`.
///
/// Legacy `v1` pre-DLL receipts (`dll_len == None && dll_sha256 == None`) are verified by companion
/// DLL PE version and immediately upgraded to full 5-field DLL [`BundleId`] on promotion (`R-11`).
pub fn at(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    store: &dyn UpdateStore,
) -> Option<Release> {
    at_with_digest(root, exe_name, companion_dll, store, &ShaDigestProvider)
}

pub(super) fn at_with_digest(
    root: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    store: &dyn UpdateStore,
    digest: &dyn DigestProvider,
) -> Option<Release> {
    let staged_hit = staged(store).is_some_and(|r| {
        bundle::matches_id_for_version_with(
            root,
            exe_name,
            companion_dll,
            &r.bundle,
            &r.version,
            digest,
        )
    });
    if staged_hit {
        let _lock = acquire_stage_lock(root)?;
        let mut promoted: Option<Release> = None;
        store
            .modify(&mut |data| {
                let Some(val) = data.staged_bundle.as_ref() else {
                    return false;
                };
                let Ok(mut r) = Release::from_json_value(val) else {
                    return false;
                };
                if !bundle::matches_id_for_version_with(
                    root,
                    exe_name,
                    companion_dll,
                    &r.bundle,
                    &r.version,
                    digest,
                ) {
                    return false;
                }
                if r.bundle.dll_len.is_none() && r.bundle.dll_sha256.is_none() {
                    let Ok(full) = bundle::identify_with(root, exe_name, companion_dll, digest)
                    else {
                        return false;
                    };
                    r.bundle = full;
                } else {
                    r.bundle.file_id = bundle::current_file_id(root, exe_name, companion_dll);
                }
                if let Ok(value) = r.to_json_value() {
                    data.installed_bundle = Some(value);
                }
                data.clear_failed_apply_on_install();
                data.installed_release = Some(InstalledRelease {
                    version: r.version.clone(),
                    sha256: r.sha256.clone(),
                    sequence: data.installed_release.as_ref().and_then(|i| i.sequence),
                });
                data.staged_bundle = None;
                promoted = Some(r);
                true
            })
            .ok();
        if let Some(r) = promoted {
            #[cfg(feature = "win-install")]
            if let Some(dir) = r.staged_dir_name(root) {
                crate::win_install::ready::clear_stage_receipt_unlocked(root, Some(&dir));
            }
            return Some(r);
        }
    }
    installed(store).filter(|r| {
        bundle::matches_id_for_version_with(
            root,
            exe_name,
            companion_dll,
            &r.bundle,
            &r.version,
            digest,
        )
    })
}

fn write_apply_failure_file(
    path: &Path,
    version: &str,
    digest: Option<&str>,
    kind: crate::store::ApplyFailureKind,
    error: &str,
) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let bytes = crate::json::to_vec(&ApplyFailure {
            version: version.to_owned(),
            digest: digest
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            kind,
            error: error.to_owned(),
        })
        .map_err(std::io::Error::other)?;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.flush()
    })();
    if let Err(err) = write_res {
        std::fs::remove_file(&tmp).ok();
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        std::fs::remove_file(&tmp).ok();
        return Err(err);
    }
    Ok(())
}

/// Strips raw ` (os error N)` suffixes from Rust `io::Error` display strings for user-facing
/// update failure messages.
pub fn default_plain_error(error: &str) -> String {
    let trimmed = error.trim();
    let mut out = String::with_capacity(trimmed.len());
    let mut rest = trimmed;
    while let Some(idx) = rest.find(" (os error ") {
        let after_prefix = &rest[idx + " (os error ".len()..];
        if let Some(close) = after_prefix.find(')') {
            let code = &after_prefix[..close];
            let valid_code = !code.is_empty()
                && code
                    .strip_prefix('-')
                    .unwrap_or(code)
                    .bytes()
                    .all(|b| b.is_ascii_digit());
            if valid_code {
                out.push_str(&rest[..idx]);
                rest = &after_prefix[close + 1..];
                continue;
            }
        }
        out.push_str(&rest[..idx + " (os error ".len()]);
        rest = after_prefix;
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Atomically writes both `updates/apply-error.json` (`v2`) and legacy
/// `updates/apply-failed.json` (`v1`) so a `v1 -> v2` rollback back into `v1` still displays the
/// failure toast.
pub fn record_apply_failure(updates: &Path, version: &str, error: &str) {
    record_apply_failure_classified(
        updates,
        version,
        None,
        crate::store::ApplyFailureKind::MechanismBlocked,
        error,
    );
}

/// Atomically writes classified failure metadata to both `apply-error.json` (`v2`) and
/// `apply-failed.json` (`v1`).
pub fn record_apply_failure_classified(
    updates: &Path,
    version: &str,
    digest: Option<&str>,
    kind: crate::store::ApplyFailureKind,
    error: &str,
) {
    std::fs::create_dir_all(updates).ok();
    write_apply_failure_file(
        &updates.join(APPLY_ERROR_FILE),
        version,
        digest,
        kind,
        error,
    )
    .ok();
    write_apply_failure_file(
        &updates.join(LEGACY_APPLY_FAILED_FILE),
        version,
        digest,
        kind,
        error,
    )
    .ok();
}

/// Removes both `apply-error.json` and legacy `apply-failed.json` inside `updates`.
pub fn clear_apply_failure(updates: &Path) {
    std::fs::remove_file(updates.join(APPLY_ERROR_FILE)).ok();
    std::fs::remove_file(updates.join(LEGACY_APPLY_FAILED_FILE)).ok();
}

fn read_apply_failure_raw(
    updates: &Path,
    running_version: &str,
    installed_version: Option<&str>,
    installed_sha256: Option<&str>,
    remove_files: bool,
) -> Option<ApplyFailure> {
    let candidates = [
        updates.join(APPLY_ERROR_FILE),
        updates.join(LEGACY_APPLY_FAILED_FILE),
    ];
    let mut parsed: Option<ApplyFailure> = None;
    for path in &candidates {
        if let Ok(raw) = std::fs::read(path) {
            if remove_files {
                std::fs::remove_file(path).ok();
            }
            if parsed.is_none()
                && let Ok(f) = crate::json::from_slice::<ApplyFailure>(&raw)
            {
                parsed = Some(f);
            }
        }
    }
    let f = parsed?;
    let version_matches =
        f.version == running_version || installed_version == Some(f.version.as_str());
    let digest_matches = match (
        f.digest.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        installed_sha256.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(fd), Some(inst)) => fd.eq_ignore_ascii_case(inst),
        (Some(_), None) => false,
        (None, _) => true,
    };
    if version_matches && digest_matches {
        clear_apply_failure(updates);
        return None;
    }
    super::log(&format!(
        "updater: previous helper couldn't install {}: {}",
        f.version, f.error
    ));
    Some(f)
}

fn format_failure_info(
    f: ApplyFailure,
    hooks: Option<&dyn crate::hooks::UpdateHooks>,
) -> crate::platform::LastApplyFailure {
    let clean = default_plain_error(&f.error);
    let detail = format!("Failed to install update {}: {clean}", f.version);
    let message = match hooks {
        Some(h) => h.format_error(&detail),
        None => detail,
    };
    crate::platform::LastApplyFailure {
        version: f.version,
        digest: f.digest.filter(|d| !d.is_empty()),
        kind: f.kind,
        message,
    }
}

/// Non-destructively peeks a pending helper apply failure from `apply-error.json` or legacy
/// `apply-failed.json`, clearing stale receipts only when `f.version` is already running/installed.
pub fn peek_apply_failure_info(
    updates: &Path,
    running_version: &str,
    installed_version: Option<&str>,
    hooks: Option<&dyn crate::hooks::UpdateHooks>,
) -> Option<crate::platform::LastApplyFailure> {
    peek_apply_failure_info_with_digest(updates, running_version, installed_version, None, hooks)
}

/// Digest-aware variant of [`peek_apply_failure_info`] that retains same-version rebuild receipts
/// whose digest differs from `installed_sha256`.
pub fn peek_apply_failure_info_with_digest(
    updates: &Path,
    running_version: &str,
    installed_version: Option<&str>,
    installed_sha256: Option<&str>,
    hooks: Option<&dyn crate::hooks::UpdateHooks>,
) -> Option<crate::platform::LastApplyFailure> {
    let f = read_apply_failure_raw(
        updates,
        running_version,
        installed_version,
        installed_sha256,
        false,
    )?;
    Some(format_failure_info(f, hooks))
}

/// Consumes and returns a pending helper apply failure from `apply-error.json` or legacy
/// `apply-failed.json` (`R-12`), stripping raw `(os error N)` suffixes and suppressing stale
/// errors for versions already running/installed.
pub fn take_apply_failure(
    updates: &Path,
    running_version: &str,
    installed_version: Option<&str>,
) -> Option<String> {
    let f = read_apply_failure_raw(updates, running_version, installed_version, None, true)?;
    let clean = default_plain_error(&f.error);
    Some(format!("Failed to install update {}: {clean}", f.version))
}

/// Consumes structured failure metadata from `apply-error.json` or legacy `apply-failed.json`.
pub fn take_apply_failure_info(
    updates: &Path,
    running_version: &str,
    installed_version: Option<&str>,
    hooks: Option<&dyn crate::hooks::UpdateHooks>,
) -> Option<crate::platform::LastApplyFailure> {
    let f = read_apply_failure_raw(updates, running_version, installed_version, None, true)?;
    Some(format_failure_info(f, hooks))
}

pub fn take_apply_failure_with(
    updates: &Path,
    running_version: &str,
    installed_version: Option<&str>,
    hooks: &dyn crate::hooks::UpdateHooks,
) -> Option<String> {
    take_apply_failure_info(updates, running_version, installed_version, Some(hooks))
        .map(|f| f.message)
}

/// Append-only microsecond-stamped `updates/apply.log` writer using `rune_core::time::Instant`.
pub struct ApplyLog {
    path: PathBuf,
    began: Instant,
    /// `(buffered, pending_bytes)`; locked only while formatting or draining the in-memory buffer.
    state: Mutex<(bool, String)>,
}

impl ApplyLog {
    pub fn new(updates: &Path) -> Self {
        Self::with_buffering(updates, false)
    }

    /// Buffers lines in memory until [`Self::flush_and_disable_buffering`] or [`Drop`].
    pub(crate) fn new_buffered(updates: &Path) -> Self {
        Self::with_buffering(updates, true)
    }

    fn with_buffering(updates: &Path, buffered: bool) -> Self {
        Self {
            path: updates.join("apply.log"),
            began: now(),
            state: Mutex::new((buffered, String::new())),
        }
    }

    pub fn line(&self, message: &str) {
        let elapsed_us = now().saturating_duration_since(self.began).as_micros();
        let pid = std::process::id();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.0 {
            writeln!(state.1, "[pid {pid}] {message} [+{elapsed_us} us]").ok();
            return;
        }
        drop(state);
        self.append_bytes(format!("[pid {pid}] {message} [+{elapsed_us} us]\n").as_bytes());
    }

    /// Flushes buffered lines in one open/write and switches later calls to immediate append.
    pub(crate) fn flush_and_disable_buffering(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.0 = false;
        let pending = std::mem::take(&mut state.1);
        drop(state);
        if !pending.is_empty() {
            self.append_bytes(pending.as_bytes());
        }
    }

    fn append_bytes(&self, bytes: &[u8]) {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let opened = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path);
        if let Ok(mut f) = opened {
            f.write_all(bytes).ok();
        }
    }
}

impl Drop for ApplyLog {
    fn drop(&mut self) {
        self.flush_and_disable_buffering();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use crate::store::{MemoryUpdateStore, UpdateStore as _};

    use super::{acquire_stage_lock, beside, clear_stage_if_dir, stage, staged};

    #[test]
    fn stage_lock_serializes_conditional_clear_against_concurrent_writer() {
        let sb =
            std::env::temp_dir().join(format!("rune-update-stage-lock-{}", std::process::id()));
        std::fs::remove_dir_all(&sb).ok();
        let root = sb.join("LockApp");
        std::fs::create_dir_all(&root).unwrap();
        let exe = "app.exe";
        let sha_old = "1".repeat(64);
        let sha_new = "2".repeat(64);
        let old_dir = beside(&root, &format!("ready-{sha_old}-1-1"));
        let new_dir = beside(&root, &format!("ready-{sha_new}-1-2"));
        for d in [&old_dir, &new_dir] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join(exe), b"MZ-app").unwrap();
        }
        let old_name = old_dir.file_name().unwrap().to_string_lossy().into_owned();
        let new_name = new_dir.file_name().unwrap().to_string_lossy().into_owned();
        let store = Arc::new(MemoryUpdateStore::default());
        stage(
            &root,
            &old_dir,
            exe,
            None,
            "2.0.0",
            &sha_old,
            store.as_ref(),
        )
        .unwrap();

        // Hold the shared exclusive OS lock while simulating a concurrent writer publishing `new_dir`.
        let held = acquire_stage_lock(&root).expect("acquire shared stage lock");
        let cleared_finished = Arc::new(AtomicBool::new(false));
        let done_bg = cleared_finished.clone();
        let (root_bg, store_bg, old_name_bg) = (root.clone(), store.clone(), old_name.clone());
        let clearer = std::thread::spawn(move || {
            clear_stage_if_dir(&root_bg, store_bg.as_ref(), &old_name_bg);
            done_bg.store(true, Ordering::Release);
        });

        // Clearer MUST block on the OS lock while held.
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !cleared_finished.load(Ordering::Acquire),
            "clear_stage_if_dir must block on the exclusive stage lock"
        );

        // Publish `new_dir` into store + disk receipt before releasing the lock.
        let new_rel = super::Release {
            version: "3.0.0".to_owned(),
            sha256: sha_new,
            bundle: super::bundle::identify(&new_dir, exe, None).unwrap(),
            dir: Some(new_name.clone()),
            channel: None,
        };
        let mut data = store.load().unwrap();
        data.staged_bundle = Some(new_rel.to_json_value().unwrap());
        store.save(&data).unwrap();
        #[cfg(feature = "win-install")]
        crate::win_install::ready::write_stage_receipt_unlocked(&root, &new_name, "3.0.0");

        drop(held);
        clearer.join().unwrap();
        assert!(cleared_finished.load(Ordering::Acquire));

        // Because the clearer serialized behind the writer, `new_dir` (3.0.0) MUST still be intact!
        let live = staged(store.as_ref()).expect("newer staged_bundle must survive");
        assert_eq!(live.version, "3.0.0");
        assert_eq!(live.dir.as_deref(), Some(new_name.as_str()));
        #[cfg(feature = "win-install")]
        assert_eq!(
            crate::win_install::read_stage_receipt(&root).map(|r| r.dir),
            Some(new_name.clone())
        );

        // Matching `new_name` clears both store and disk receipts cleanly.
        clear_stage_if_dir(&root, store.as_ref(), &new_name);
        assert!(staged(store.as_ref()).is_none());
        #[cfg(feature = "win-install")]
        assert!(crate::win_install::read_stage_receipt(&root).is_none());

        std::fs::remove_dir_all(&sb).ok();
    }

    #[test]
    fn apply_log_buffered_defers_io_until_flush_and_flushes_on_drop() {
        let sb =
            std::env::temp_dir().join(format!("rune-update-apply-log-buf-{}", std::process::id()));
        std::fs::remove_dir_all(&sb).ok();
        let updates = sb.join("updates");
        let log_path = updates.join("apply.log");
        let pid_prefix = format!("[pid {}] ", std::process::id());

        let log = super::ApplyLog::new_buffered(&updates);
        log.line("first");
        log.line("second");
        assert!(!updates.exists(), "buffered log must not create directory");
        assert!(!log_path.exists(), "buffered log must not create file");

        log.flush_and_disable_buffering();
        let after_flush = std::fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = after_flush.lines().collect();
        assert_eq!(lines.len(), 2, "{after_flush}");
        assert!(lines[0].starts_with(&format!("{pid_prefix}first [+")));
        assert!(lines[0].ends_with(" us]"));
        assert!(lines[1].starts_with(&format!("{pid_prefix}second [+")));
        assert!(lines[1].ends_with(" us]"));

        log.line("third");
        let after_third = std::fs::read_to_string(&log_path).unwrap();
        assert_eq!(after_third.lines().count(), 3, "{after_third}");
        assert!(after_third.contains("third [+"));
        drop(log);

        let updates_drop = sb.join("updates-drop");
        let drop_path = updates_drop.join("apply.log");
        {
            let drop_log = super::ApplyLog::new_buffered(&updates_drop);
            drop_log.line("on-drop");
            assert!(!drop_path.exists());
        }
        let dropped = std::fs::read_to_string(&drop_path).unwrap();
        assert!(dropped.starts_with(&format!("{pid_prefix}on-drop [+")));
        assert!(dropped.ends_with(" us]\n"));

        std::fs::remove_dir_all(&sb).ok();
    }
}
