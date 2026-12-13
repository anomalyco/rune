//! Windows staged/installed bundle receipts, legacy v1 `rune.stagedBundle` promotion into full
//! companion-DLL `rune.installedBundle`, dual-read `apply-error.json` + legacy `apply-failed.json`,
//! and microsecond-stamped `apply.log` tracing.

#![forbid(unsafe_code)]

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use rune_core::time::{Instant, now};
use serde::{Deserialize, Serialize};

use crate::store::{InstalledRelease, UpdateStore};

use super::beside;
use super::bundle::{self, BundleId};

/// Canonical `v2` Windows helper apply-error filename inside `updates/`.
pub const APPLY_ERROR_FILE: &str = "apply-error.json";
/// Legacy `v1` Windows helper apply-error filename dual-read for mixed-version upgrades (`R-12`).
pub const LEGACY_APPLY_FAILED_FILE: &str = "apply-failed.json";

/// Persisted bundle receipt stored in [`crate::store::StoreData::staged_bundle`] /
/// [`crate::store::StoreData::installed_bundle`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    pub sha256: String,
    pub bundle: BundleId,
    /// Sibling folder name beside `root` (e.g. `.MyApp.ready-<sha>-<pid>-<seq>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

impl Release {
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

#[derive(Deserialize)]
struct ApplyFailure {
    version: String,
    error: String,
}

#[derive(Serialize)]
struct ApplyFailureRef<'a> {
    version: &'a str,
    error: &'a str,
}

/// Reads the staged bundle receipt from `store`.
pub fn staged(store: &dyn UpdateStore) -> Option<Release> {
    let val = store.load().ok()?.staged_bundle?;
    serde_json::from_value(val).ok()
}

/// Reads the installed bundle receipt from `store`.
pub fn installed(store: &dyn UpdateStore) -> Option<Release> {
    let val = store.load().ok()?.installed_bundle?;
    serde_json::from_value(val).ok()
}

/// Clears the staged bundle receipt in `store` and its matching on-disk `.<folder>.stage-receipt.json`
/// from a single `store.load()` snapshot, only when the recorded stage directory matches
/// `only_if_dir` (ASCII case-insensitive).
pub fn clear_stage_if_dir(root: &Path, store: &dyn UpdateStore, only_if_dir: &str) {
    if let Ok(mut data) = store.load()
        && let Some(val) = data.staged_bundle.as_ref()
        && let Ok(rel) = Release::deserialize(val)
        && rel
            .staged_dir_name(root)
            .is_some_and(|dir| dir.eq_ignore_ascii_case(only_if_dir))
    {
        data.staged_bundle = None;
        store.save(&data).ok();
    }
    #[cfg(feature = "win-install")]
    crate::win_install::clear_stage_receipt(root, Some(only_if_dir));
    #[cfg(not(feature = "win-install"))]
    let _ = (root, only_if_dir);
}

/// Clears the staged bundle receipt in `store` and its matching on-disk `.<folder>.stage-receipt.json`.
pub fn clear_stage(root: &Path, store: &dyn UpdateStore) {
    let prev_dir = staged(store).and_then(|r| r.staged_dir_name(root));
    if let Ok(mut data) = store.load() {
        data.staged_bundle = None;
        store.save(&data).ok();
    }
    #[cfg(feature = "win-install")]
    if let Some(dir) = prev_dir.as_deref() {
        crate::win_install::clear_stage_receipt(root, Some(dir));
    }
    #[cfg(not(feature = "win-install"))]
    let _ = (root, prev_dir);
}

/// Identifies `path`, writes the staged bundle receipt to `store`, and writes the shared on-disk
/// `.<folder>.stage-receipt.json` beside `root`.
pub fn stage(
    root: &Path,
    path: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    version: &str,
    sha256: &str,
    store: &dyn UpdateStore,
) -> Result<Release, String> {
    let id = bundle::identify(path, exe_name, companion_dll)
        .map_err(|e| format!("could not identify staged bundle: {e}"))?;
    let dir = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let rel = Release {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        bundle: id,
        dir: dir.clone(),
    };
    let value = serde_json::to_value(&rel)
        .map_err(|e| format!("could not serialize staged receipt: {e}"))?;
    let mut data = store
        .load()
        .map_err(|e| format!("could not load updater store: {e}"))?;
    data.staged_bundle = Some(value);
    store
        .save(&data)
        .map_err(|e| format!("could not save updater store: {e}"))?;
    #[cfg(feature = "win-install")]
    if let Some(dir_name) = dir.as_deref() {
        crate::win_install::write_stage_receipt(root, dir_name, version);
    }
    #[cfg(not(feature = "win-install"))]
    let _ = root;
    Ok(rel)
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
    let r = staged(store)?;
    if r.version != version || r.sha256 != sha256 {
        return None;
    }
    let path = r.staged_path(root);
    bundle::matches_id_for_version(&path, exe_name, companion_dll, &r.bundle, &r.version)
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
    if let Some(mut r) = staged(store).filter(|r| {
        bundle::matches_id_for_version(root, exe_name, companion_dll, &r.bundle, &r.version)
    }) {
        if r.bundle.dll_len.is_none() && r.bundle.dll_sha256.is_none() {
            let Ok(full) = bundle::identify(root, exe_name, companion_dll) else {
                return None;
            };
            r.bundle = full;
        } else {
            r.bundle.file_id = bundle::current_file_id(root, exe_name, companion_dll);
        }
        if let Ok(mut data) = store.load() {
            if let Ok(value) = serde_json::to_value(&r) {
                data.installed_bundle = Some(value);
            }
            data.installed_release = Some(InstalledRelease {
                version: r.version.clone(),
                sha256: r.sha256.clone(),
                sequence: data.installed_release.as_ref().and_then(|i| i.sequence),
            });
            data.staged_bundle = None;
            store.save(&data).ok();
        }
        #[cfg(feature = "win-install")]
        if let Some(dir) = r.staged_dir_name(root) {
            crate::win_install::clear_stage_receipt(root, Some(&dir));
        }
        return Some(r);
    }
    installed(store).filter(|r| {
        bundle::matches_id_for_version(root, exe_name, companion_dll, &r.bundle, &r.version)
    })
}

fn write_apply_failure_file(path: &Path, version: &str, error: &str) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let file = std::fs::File::create(&tmp)?;
        let mut writer = std::io::BufWriter::new(file);
        serde_json::to_writer(&mut writer, &ApplyFailureRef { version, error })
            .map_err(std::io::Error::other)?;
        writer.flush()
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
    std::fs::create_dir_all(updates).ok();
    write_apply_failure_file(&updates.join(APPLY_ERROR_FILE), version, error).ok();
    write_apply_failure_file(&updates.join(LEGACY_APPLY_FAILED_FILE), version, error).ok();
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
) -> Option<ApplyFailure> {
    let candidates = [
        updates.join(APPLY_ERROR_FILE),
        updates.join(LEGACY_APPLY_FAILED_FILE),
    ];
    let mut parsed: Option<ApplyFailure> = None;
    for path in &candidates {
        if let Ok(raw) = std::fs::read(path) {
            std::fs::remove_file(path).ok();
            if parsed.is_none()
                && let Ok(f) = serde_json::from_slice::<ApplyFailure>(&raw)
            {
                parsed = Some(f);
            }
        }
    }
    let f = parsed?;
    if f.version == running_version || installed_version == Some(f.version.as_str()) {
        return None;
    }
    super::log(&format!(
        "updater: previous helper couldn't install {}: {}",
        f.version, f.error
    ));
    Some(f)
}

/// Consumes and returns a pending helper apply failure from `apply-error.json` or legacy
/// `apply-failed.json` (`R-12`), stripping raw `(os error N)` suffixes and suppressing stale
/// errors for versions already running/installed.
pub fn take_apply_failure(
    updates: &Path,
    running_version: &str,
    installed_version: Option<&str>,
) -> Option<String> {
    let f = read_apply_failure_raw(updates, running_version, installed_version)?;
    let clean = default_plain_error(&f.error);
    Some(format!("Failed to install update {}: {clean}", f.version))
}

/// Like [`take_apply_failure`], routing the cleaned error message through
/// [`crate::hooks::UpdateHooks::format_error`].
pub fn take_apply_failure_with(
    updates: &Path,
    running_version: &str,
    installed_version: Option<&str>,
    hooks: &dyn crate::hooks::UpdateHooks,
) -> Option<String> {
    let f = read_apply_failure_raw(updates, running_version, installed_version)?;
    let clean = default_plain_error(&f.error);
    let detail = format!("Failed to install update {}: {clean}", f.version);
    Some(hooks.format_error(&detail))
}

/// Append-only microsecond-stamped `updates/apply.log` writer using `rune_core::time::Instant`.
pub struct ApplyLog {
    path: PathBuf,
    began: Instant,
}

impl ApplyLog {
    pub fn new(updates: &Path) -> Self {
        Self {
            path: updates.join("apply.log"),
            began: now(),
        }
    }

    pub fn line(&self, message: &str) {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let elapsed_us = now().saturating_duration_since(self.began).as_micros();
            writeln!(
                f,
                "[pid {}] {message} [+{elapsed_us} us]",
                std::process::id()
            )
            .ok();
        }
    }
}
