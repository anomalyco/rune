//! macOS updater receipts, per-bundle secondary-volume staging roots, and housekeeping sweeps:
//! - `staged-bundle.json`: O(1) `(dev, ino, size, ctime_nsec)` metadata for fast pre-handoff
//!   verification and cross-restart `ready-*` adoption (backward-compatible with pre-O(1) `v1`
//!   receipts where `app_ino == 0`).
//! - `installed-bundle.json`: records the swapped executable's `(dev, ino)` so a running process
//!   can detect an already-installed update or external DMG replacement.
//! - `apply-error.json`: persists out-of-process `--apply-update` failures across rollback.
//! - Per-bundle secondary-volume stage roots (`.{bundle_slug}.updates-<uid>`) preventing
//!   side-by-side channels on `/Volumes/*` from sweeping each other's stages (`R-14`), while
//!   adopting legacy stage roots such as `.OpenCode-Rune.updates-<uid>`.

use std::io;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::store::{InstalledRelease, UpdateStore};

pub const INSTALLED_RECEIPT: &str = "installed-bundle.json";
pub const STAGED_RECEIPT: &str = "staged-bundle.json";
pub const APPLY_ERROR_RECEIPT: &str = "apply-error.json";

/// Returns the current effective UID (`geteuid(2)`).
#[allow(unsafe_code)]
pub fn current_euid() -> u32 {
    // SAFETY: `geteuid(2)` is always safe to call and never fails.
    unsafe { libc::geteuid() }
}

/// Returns `true` when `pid` still exists (`kill(pid, 0)` succeeds or returns `EPERM`).
#[allow(unsafe_code)]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    // SAFETY: `kill(pid, 0)` only checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Computes the per-bundle secondary-volume staging root `.{bundle_slug}.updates-<uid>` beside
/// `app` (`R-14`).
pub fn target_volume_stage_dir(app: &Path, bundle_slug: &str) -> Option<PathBuf> {
    let parent = app.parent()?;
    let safe_slug = sanitize_slug(bundle_slug);
    Some(parent.join(format!(".{safe_slug}.updates-{}", current_euid())))
}

/// Computes an optional legacy secondary-volume stage root (for example `.OpenCode-Rune.updates-<uid>`
/// when `legacy_name` is `"OpenCode-Rune"`).
pub fn legacy_volume_stage_dir(app: &Path, legacy_name: &str) -> Option<PathBuf> {
    let parent = app.parent()?;
    let trimmed = legacy_name.trim();
    if trimmed.is_empty() || trimmed.contains(['/', '\\', '\0']) {
        return None;
    }
    Some(parent.join(format!(".{trimmed}.updates-{}", current_euid())))
}

fn sanitize_slug(slug: &str) -> String {
    let mut out = String::with_capacity(slug.len());
    for ch in slug.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(['-', '.']).to_owned();
    if trimmed.is_empty() {
        "rune-app".to_owned()
    } else {
        trimmed
    }
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
}

/// True when `path` is a non-symlink directory owned by the current effective UID with strict
/// `0700` permissions so no other local user can tamper with staged bundles inside it.
pub fn is_private_owned_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        !m.file_type().is_symlink()
            && m.is_dir()
            && (m.mode() & 0o777) == 0o700
            && m.uid() == current_euid()
    })
}

/// Creates `path` (if missing), verifies it is a non-symlink directory owned by the current
/// effective UID, and enforces `0700` permissions.
pub fn ensure_private_dir(path: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(path).is_err() {
        std::fs::create_dir_all(path)
            .map_err(|e| format!("could not create {}: {e}", path.display()))?;
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} is not a real directory", path.display()));
    }
    if meta.uid() != current_euid() {
        return Err(format!(
            "{} is not owned by the current user",
            path.display()
        ));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("could not set 0700 on {}: {e}", path.display()))?;
    Ok(())
}

fn parse_pid_prefix(rest: &str) -> Option<u32> {
    rest.split_once('-')?.0.parse().ok()
}

fn parse_ready_pid(rest: &str) -> Option<u32> {
    let (_, tail) = rest.split_once('-')?;
    parse_pid_prefix(tail)
}

fn is_valid_ready_dir_name(name: &str, sha256: &str) -> bool {
    let Some(rest) = name.strip_prefix("ready-") else {
        return false;
    };
    let Some(tail) = rest.strip_prefix(sha256).and_then(|s| s.strip_prefix('-')) else {
        return false;
    };
    parse_pid_prefix(tail).is_some()
        && !name.contains(['/', '\\', '\0', ':'])
        && !name.contains("..")
}

/// Sweeps dead-PID `stage-*` directories and orphaned `ready-*` directories inside `stage_root`
/// while preserving the single active `ready-*` directory referenced by `staged-bundle.json`
/// (plus any live-PID workspace).
pub fn sweep_old_stages(stage_root: &Path, updates_dir: &Path) {
    if !is_real_dir(stage_root) {
        return;
    }
    let active_ready = read_staged_receipt(updates_dir).and_then(|r| {
        let dir = r.ready_dir(updates_dir)?;
        let parent = dir.parent()?;
        same_dir(parent, stage_root).then_some(r.dir)
    });
    let Ok(entries) = std::fs::read_dir(stage_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !entry
            .file_type()
            .is_ok_and(|ft| ft.is_dir() && !ft.is_symlink())
        {
            continue;
        }
        let sweep = if let Some(rest) = name_str.strip_prefix("stage-") {
            !parse_pid_prefix(rest).is_some_and(pid_alive)
        } else if let Some(rest) = name_str.strip_prefix("ready-") {
            active_ready.as_deref() != Some(name_str)
                && !parse_ready_pid(rest).is_some_and(pid_alive)
        } else {
            false
        };
        if sweep {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

/// Removes dead-PID swap leftovers beside `app` (and non-symlink legacy `.update`/`.previous` dirs),
/// never following symlinks and never touching leftovers of a still-running process.
pub fn sweep_swap_leftovers(app: &Path) {
    let Some(parent) = app.parent().filter(|p| is_real_dir(p)) else {
        return;
    };
    let Some(name) = app.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let (legacy_u, legacy_p) = (format!(".{name}.update"), format!(".{name}.previous"));
    let prefixes = [
        format!(".{name}.update-"),
        format!(".{name}.previous-"),
        format!(".{name}.incoming-"),
        format!(".{name}.failed-"),
    ];
    for entry in entries.flatten() {
        let n = entry.file_name();
        let Some(n) = n.to_str() else { continue };
        let dead = n == legacy_u
            || n == legacy_p
            || prefixes
                .iter()
                .find_map(|p| n.strip_prefix(p.as_str()))
                .and_then(parse_pid_prefix)
                .is_some_and(|pid| !pid_alive(pid));
        if dead
            && entry
                .file_type()
                .is_ok_and(|ft| ft.is_dir() && !ft.is_symlink())
        {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

/// Persisted `installed-bundle.json` receipt (`v1`-compatible schema).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InstalledBundle {
    pub version: String,
    pub sha256: String,
    pub dev: u64,
    pub ino: u64,
}

/// O(1) inode/size/ctime metadata recorded after full bundle verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StagedMeta {
    pub exe_dev: u64,
    pub exe_ino: u64,
    pub exe_size: u64,
    pub exe_ctime_nsec: i64,
    pub app_dev: u64,
    pub app_ino: u64,
}

/// Persisted `staged-bundle.json` receipt (`v1`-compatible schema).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct StagedBundle {
    pub version: String,
    pub sha256: String,
    pub dir: String,
    /// Optional target-volume staging root (e.g. `.{bundle_slug}.updates-<uid>` or legacy
    /// `.OpenCode-Rune.updates-<uid>`) when the bundle lives on a different volume than `updates`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    pub exe_dev: u64,
    pub exe_ino: u64,
    #[serde(default)]
    pub exe_size: u64,
    #[serde(default)]
    pub exe_ctime_nsec: i64,
    #[serde(default)]
    pub app_dev: u64,
    #[serde(default)]
    pub app_ino: u64,
}

impl StagedBundle {
    /// Returns `true` when this receipt is compatible with `active_channel` (accepting legacy
    /// receipts with `channel: None` and refusing any receipt tagged for a different channel).
    pub fn matches_channel(&self, active_channel: &str) -> bool {
        match self.channel.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => true,
            Some(ch) => ch == active_channel.trim(),
        }
    }

    /// Returns full O(1) verification metadata, or `None` for pre-O(1) `v1` receipts where
    /// `app_ino == 0` or `exe_size == 0` (triggering full `verify_bundle`).
    pub fn meta(&self) -> Option<StagedMeta> {
        (self.app_ino != 0 && self.exe_size != 0).then_some(StagedMeta {
            exe_dev: self.exe_dev,
            exe_ino: self.exe_ino,
            exe_size: self.exe_size,
            exe_ctime_nsec: self.exe_ctime_nsec,
            app_dev: self.app_dev,
            app_ino: self.app_ino,
        })
    }

    /// Resolves the `ready-*` directory, verifying any external volume `root` is absolute,
    /// non-symlink, `0700`, and owned by the current UID.
    pub fn ready_dir(&self, updates: &Path) -> Option<PathBuf> {
        match self.root.as_deref() {
            None => Some(updates.join(&self.dir)),
            Some(root) => {
                let root_path = Path::new(root);
                (root_path.is_absolute() && is_private_owned_dir(root_path))
                    .then(|| root_path.join(&self.dir))
            }
        }
    }
}

/// Persisted `apply-error.json` receipt (`v1 <-> v2` backward-compatible).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ApplyError {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default)]
    pub kind: crate::store::ApplyFailureKind,
    pub message: String,
}

/// Alias matching the cross-platform `ApplyFailure` receipt name.
pub type ApplyFailure = ApplyError;

pub fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

pub fn file_dev(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.dev())
}

/// Returns `true` when `a` and `b` resolve to the same physical directory inode `(st_dev, st_ino)`
/// (handling macOS case-insensitive APFS and `/var` vs `/private/var` symlinks).
pub fn same_dir(a: &Path, b: &Path) -> bool {
    matches!((file_id(a), file_id(b)), (Some(x), Some(y)) if x == y)
}

pub fn staged_meta(app: &Path, exe: &Path) -> Option<StagedMeta> {
    let app_m = std::fs::symlink_metadata(app).ok()?;
    if app_m.file_type().is_symlink() || !app_m.is_dir() {
        return None;
    }
    let exe_m = std::fs::symlink_metadata(exe).ok()?;
    if exe_m.file_type().is_symlink() || !exe_m.is_file() {
        return None;
    }
    let exe_ctime_nsec = exe_m
        .ctime()
        .saturating_mul(1_000_000_000)
        .saturating_add(exe_m.ctime_nsec());
    Some(StagedMeta {
        exe_dev: exe_m.dev(),
        exe_ino: exe_m.ino(),
        exe_size: exe_m.size(),
        exe_ctime_nsec,
        app_dev: app_m.dev(),
        app_ino: app_m.ino(),
    })
}

fn write_json_atomic(
    updates: &Path,
    filename: &str,
    tmp_prefix: &str,
    bytes: &[u8],
) -> Result<(), String> {
    std::fs::create_dir_all(updates).map_err(|e| format!("could not create update dir: {e}"))?;
    let tmp = updates.join(format!("{tmp_prefix}-{}", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, bytes) {
        std::fs::remove_file(&tmp).ok();
        return Err(format!("could not write {filename}: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, updates.join(filename)) {
        std::fs::remove_file(&tmp).ok();
        return Err(format!("could not persist {filename}: {e}"));
    }
    Ok(())
}

pub fn read_staged_receipt(updates: &Path) -> Option<StagedBundle> {
    let text = std::fs::read_to_string(updates.join(STAGED_RECEIPT)).ok()?;
    let r: StagedBundle = serde_json::from_str(&text).ok()?;
    (r.sha256.len() == 64 && is_valid_ready_dir_name(&r.dir, &r.sha256)).then_some(r)
}

pub fn write_staged_receipt(
    updates: &Path,
    stage_root: &Path,
    dir_name: &str,
    meta: StagedMeta,
    version: &str,
    sha256: &str,
) -> Result<(), String> {
    write_staged_receipt_with_channel(updates, stage_root, dir_name, meta, version, sha256, None)
}

pub fn write_staged_receipt_with_channel(
    updates: &Path,
    stage_root: &Path,
    dir_name: &str,
    meta: StagedMeta,
    version: &str,
    sha256: &str,
    channel: Option<&str>,
) -> Result<(), String> {
    let root = (!same_dir(stage_root, updates))
        .then(|| stage_root.to_str().map(str::to_owned))
        .flatten();
    let channel = channel
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let json = serde_json::to_vec(&StagedBundle {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        dir: dir_name.to_owned(),
        root,
        channel,
        exe_dev: meta.exe_dev,
        exe_ino: meta.exe_ino,
        exe_size: meta.exe_size,
        exe_ctime_nsec: meta.exe_ctime_nsec,
        app_dev: meta.app_dev,
        app_ino: meta.app_ino,
    })
    .map_err(|e| format!("could not encode {STAGED_RECEIPT}: {e}"))?;
    write_json_atomic(updates, STAGED_RECEIPT, "staged-bundle.tmp", &json)
}

pub fn clear_staged_receipt(updates: &Path) {
    std::fs::remove_file(updates.join(STAGED_RECEIPT)).ok();
}

pub fn read_installed_receipt(updates: &Path) -> Option<InstalledBundle> {
    let text = std::fs::read_to_string(updates.join(INSTALLED_RECEIPT)).ok()?;
    let r: InstalledBundle = serde_json::from_str(&text).ok()?;
    (r.sha256.len() == 64).then_some(r)
}

/// Promotes `installed-bundle.json` into `store.installed_release` when the running executable's
/// `(dev, ino)` matches the receipt written by a post-close swap. If neither the running
/// executable nor the current bundle at the install path matches (e.g. replaced from a DMG),
/// removes the stale receipt and clears matching store metadata.
pub fn sync_installed_receipt(
    updates: &Path,
    running_exe: &Path,
    installed_exe: &Path,
    store: &dyn UpdateStore,
) {
    let Some(r) = read_installed_receipt(updates) else {
        return;
    };
    if file_id(running_exe) == Some((r.dev, r.ino)) {
        let ver = r.version.clone();
        let sha = r.sha256.clone();
        store
            .modify(&mut |data| {
                let already = data
                    .installed_release
                    .as_ref()
                    .is_some_and(|cur| cur.version == ver && cur.sha256.eq_ignore_ascii_case(&sha));
                if !already {
                    data.installed_release = Some(InstalledRelease {
                        version: ver.clone(),
                        sha256: sha.clone(),
                        sequence: data.installed_release.as_ref().and_then(|p| p.sequence),
                    });
                    data.clear_failed_apply_on_install();
                    true
                } else {
                    data.clear_failed_apply_if_succeeded(&ver)
                }
            })
            .ok();
    } else if file_id(installed_exe) != Some((r.dev, r.ino)) {
        std::fs::remove_file(updates.join(INSTALLED_RECEIPT)).ok();
        store
            .modify(&mut |data| {
                let matches = data
                    .installed_release
                    .as_ref()
                    .is_some_and(|cur| cur.version == r.version && cur.sha256 == r.sha256);
                if matches {
                    data.installed_release = None;
                }
                matches
            })
            .ok();
    }
}

pub fn write_installed_receipt(updates: &Path, placed_exe: &Path, version: &str, sha256: &str) {
    let Some((dev, ino)) = file_id(placed_exe) else {
        return;
    };
    let Ok(json) = serde_json::to_vec(&InstalledBundle {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        dev,
        ino,
    }) else {
        return;
    };
    if let Err(e) = write_json_atomic(updates, INSTALLED_RECEIPT, "installed-bundle.tmp", &json) {
        eprintln!("updater: {e}");
    }
}

pub fn record_apply_failure(updates: &Path, version: &str, message: &str) {
    record_apply_failure_classified(
        updates,
        version,
        None,
        crate::store::ApplyFailureKind::MechanismBlocked,
        message,
    );
}

pub fn record_apply_failure_classified(
    updates: &Path,
    version: &str,
    digest: Option<&str>,
    kind: crate::store::ApplyFailureKind,
    message: &str,
) {
    let Ok(json) = serde_json::to_vec(&ApplyError {
        version: version.to_owned(),
        digest: digest
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        kind,
        message: message.to_owned(),
    }) else {
        return;
    };
    write_json_atomic(updates, APPLY_ERROR_RECEIPT, "apply-error.tmp", &json).ok();
}

pub fn clear_apply_failure(updates: &Path) {
    std::fs::remove_file(updates.join(APPLY_ERROR_RECEIPT)).ok();
}

pub fn peek_apply_failure_info(updates: &Path) -> Option<crate::platform::LastApplyFailure> {
    let text = std::fs::read_to_string(updates.join(APPLY_ERROR_RECEIPT)).ok()?;
    let r: ApplyError = serde_json::from_str(&text).ok()?;
    Some(crate::platform::LastApplyFailure {
        message: format!("Could not install {}: {}", r.version, r.message),
        version: r.version,
        digest: r.digest.filter(|d| !d.is_empty()),
        kind: r.kind,
    })
}

pub fn take_apply_failure_info(updates: &Path) -> Option<crate::platform::LastApplyFailure> {
    let path = updates.join(APPLY_ERROR_RECEIPT);
    let text = std::fs::read_to_string(&path).ok()?;
    std::fs::remove_file(&path).ok();
    let r: ApplyError = serde_json::from_str(&text).ok()?;
    Some(crate::platform::LastApplyFailure {
        message: format!("Could not install {}: {}", r.version, r.message),
        version: r.version,
        digest: r.digest.filter(|d| !d.is_empty()),
        kind: r.kind,
    })
}

pub fn take_apply_failure(updates: &Path) -> Option<String> {
    take_apply_failure_info(updates).map(|f| f.message)
}

/// Checks whether an administrator turned updates off via `DisableUpdates` in macOS defaults or
/// managed preferences for `bundle_id`.
pub fn updates_disabled_by_policy(bundle_id: &str) -> bool {
    let user = rune_core::env::var("USER").unwrap_or_default();
    let domains = [
        bundle_id.to_owned(),
        format!("/Library/Preferences/{bundle_id}"),
        format!("/Library/Managed Preferences/{bundle_id}"),
        format!("/Library/Managed Preferences/{user}/{bundle_id}"),
    ];
    domains.iter().any(|domain| {
        Command::new("/usr/bin/defaults")
            .args(["read", domain, "DisableUpdates"])
            .output()
            .is_ok_and(|out| {
                out.status.success()
                    && matches!(
                        String::from_utf8_lossy(&out.stdout)
                            .trim()
                            .to_ascii_lowercase()
                            .as_str(),
                        "1" | "true" | "yes"
                    )
            })
    })
}

/// Default macOS updates directory under `~/Library/Caches/<bundle_id>/Updates`.
pub fn default_updates_dir(bundle_id: &str) -> PathBuf {
    if let Some(home) = rune_core::env::var_os("HOME") {
        PathBuf::from(home)
            .join("Library/Caches")
            .join(bundle_id)
            .join("Updates")
    } else {
        std::env::temp_dir().join(format!("{bundle_id}-updates"))
    }
}

/// Resolves the staging root for `app`: when `app` lives on a different volume than `updates_dir`
/// and its parent is writable, stages inside `0700` `.{app_slug}.updates-<uid>/` on `app`'s
/// volume (`R-14`) so `renamex_np(RENAME_SWAP)` stays same-volume O(1).
pub fn resolve_stage_root(app: &Path, updates_dir: &Path, app_slug: &str) -> PathBuf {
    std::fs::create_dir_all(updates_dir).ok();
    let Some(app_dev) = file_dev(app) else {
        return updates_dir.to_path_buf();
    };
    let Some(updates_dev) = file_dev(updates_dir) else {
        return updates_dir.to_path_buf();
    };
    if app_dev == updates_dev {
        return updates_dir.to_path_buf();
    }
    let Some(parent) = app.parent() else {
        return updates_dir.to_path_buf();
    };
    if super::bundle::probe_writable_dir(parent).is_err() {
        return updates_dir.to_path_buf();
    }
    let Some(vol_dir) = target_volume_stage_dir(app, app_slug) else {
        return updates_dir.to_path_buf();
    };
    if ensure_private_dir(&vol_dir).is_ok() {
        vol_dir
    } else {
        updates_dir.to_path_buf()
    }
}

/// O(1) receipt-backed pre-handoff check (zero subprocesses): confirms `ready_dir` is `0700`
/// user-owned, `(dev, ino, size, ctime_nsec)` matches `expected`, and `Info.plist` (XML or
/// binary `bplist00`) carries `(expected_bundle_id, expected_version)` under
/// [`super::bundle::DEFAULT_VERSION_KEY`].
pub fn verify_quick_stage(
    ready_dir: &Path,
    app: &Path,
    exe_rel: &Path,
    expected: Option<StagedMeta>,
    expected_bundle_id: &str,
    expected_version: &str,
) -> Result<(), String> {
    verify_quick_stage_with_key(
        ready_dir,
        app,
        exe_rel,
        expected,
        expected_bundle_id,
        expected_version,
        super::bundle::DEFAULT_VERSION_KEY,
    )
}

/// Like [`verify_quick_stage`], reading the staged bundle version from `version_key`.
pub fn verify_quick_stage_with_key(
    ready_dir: &Path,
    app: &Path,
    exe_rel: &Path,
    expected: Option<StagedMeta>,
    expected_bundle_id: &str,
    expected_version: &str,
    version_key: &str,
) -> Result<(), String> {
    let Some(expected) = expected else {
        return Err("staged bundle has no O(1) metadata receipt".to_owned());
    };
    if !is_private_owned_dir(ready_dir) {
        return Err(format!(
            "staged dir {} is not a private 0700 user-owned directory",
            ready_dir.display()
        ));
    }
    let actual = staged_meta(app, &app.join(exe_rel))
        .ok_or_else(|| "could not stat staged bundle or executable".to_owned())?;
    if actual != expected {
        return Err("staged bundle inode, size, or ctime changed since verification".to_owned());
    }
    let (id, version) = super::bundle::read_plist_identity_with_key(app, version_key)?;
    if id != expected_bundle_id {
        return Err(format!(
            "staged Info.plist bundle ID {id} did not match {expected_bundle_id}"
        ));
    }
    if version != expected_version {
        return Err(format!(
            "staged Info.plist version {version} did not match {expected_version}"
        ));
    }
    Ok(())
}

/// Sweeps dead staging workspaces across `updates_dir`, the per-bundle secondary-volume root,
/// and any optional legacy volume stage root, plus swap leftovers beside `app`.
pub fn sweep_startup_workspace(
    app: &Path,
    updates_dir: &Path,
    app_slug: &str,
    legacy_stage_slug: Option<&str>,
) {
    let mut swept: Vec<(u64, u64)> = Vec::with_capacity(3);
    let mut sweep_once = |root: &Path| {
        if let Some(id) = file_id(root) {
            if swept.contains(&id) {
                return;
            }
            swept.push(id);
            sweep_old_stages(root, updates_dir);
        }
    };
    sweep_once(updates_dir);
    if let Some(vol_dir) = target_volume_stage_dir(app, app_slug) {
        sweep_once(&vol_dir);
    }
    if let Some(legacy) = legacy_stage_slug
        && let Some(leg_dir) = legacy_volume_stage_dir(app, legacy)
    {
        sweep_once(&leg_dir);
    }
    sweep_swap_leftovers(app);
}

/// Records the newly installed release version and SHA-256 into `store`.
pub fn record_installed_in_store(store: &dyn UpdateStore, version: String, sha256: String) {
    store
        .modify(&mut |data| {
            data.clear_failed_apply_on_install();
            data.installed_release = Some(InstalledRelease {
                version: version.clone(),
                sha256: sha256.clone(),
                sequence: data.installed_release.as_ref().and_then(|r| r.sequence),
            });
            true
        })
        .ok();
}
