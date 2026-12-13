//! Universal unpacked Linux user install (`<prefix>/bin/<package>` + `install.json`), staging
//! verification, parallel `extra_warm_binaries` warming, and unconditional `fdatasync`.
//!
//! CLI bootstrapping (`--install-linux` / `--uninstall-linux`) and forbidden-prefix guards live
//! in [`super::install_cli`] and are re-exported here for callers.

#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::LinuxUpdateConfig;
use super::appimage;
use super::dirfd::{self, VerifiedDir};
use super::xdg;

pub use super::install_cli::{
    has_user_data_sentinels, install_linux, install_linux_in, is_forbidden_prefix, uninstall_linux,
    uninstall_linux_in,
};

pub const INSTALL_RECEIPT_NAME: &str = "install.json";
pub const INSTALL_SCHEMA: u32 = 1;
pub const UNPACKED_SUBDIR: &str = "unpacked";

pub(super) const ICON_SIZES: &[u32] = &[16, 22, 24, 32, 48, 64, 128, 256, 512];
pub(super) static INSTALL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InstallReceipt {
    pub schema: u32,
    pub channel: String,
    pub installed_at: u64,
    pub xdg_registered: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installed_icons: Vec<String>,
}

pub(super) fn now_unix_secs() -> u64 {
    rune_core::time::system_now()
        .duration_since(rune_core::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Reads and validates `<root>/install.json`, requiring a user-owned regular non-symlink file
/// with `schema == 1`.
pub fn read_install_receipt(root: &Path) -> Option<InstallReceipt> {
    let path = root.join(INSTALL_RECEIPT_NAME);
    let uid = dirfd::effective_uid();
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || (uid != 0 && meta.uid() != uid) {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let receipt: InstallReceipt = serde_json::from_str(&text).ok()?;
    (receipt.schema == INSTALL_SCHEMA && !receipt.channel.is_empty()).then_some(receipt)
}

/// Atomically writes `<root>/install.json` with `0644` permissions.
pub fn write_install_receipt(root: &Path, receipt: &InstallReceipt) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(receipt)
        .map_err(|e| format!("could not encode {INSTALL_RECEIPT_NAME}: {e}"))?;
    xdg::write_file_atomic(root, INSTALL_RECEIPT_NAME, &bytes, 0o644)
}

/// Carries `<installed_root>/install.json` forward into `<staged_unpacked>/install.json` before
/// swapping so the replacement install keeps its channel, XDG registration, and managed icon list.
pub fn carry_install_receipt(
    installed_root: &Path,
    staged_unpacked: &Path,
    cfg: &LinuxUpdateConfig,
) -> Result<(), String> {
    let receipt = match read_install_receipt(installed_root) {
        Some(mut prev) => {
            if !cfg.receipt_matches_channel(&prev.channel) {
                return Err(format!(
                    "refusing to carry install receipt for channel '{}' with '{}' build",
                    prev.channel,
                    cfg.effective_build_channel()
                ));
            }
            prev.channel = cfg.normalize_channel(&prev.channel).to_owned();
            prev
        }
        None => InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: cfg
                .normalize_channel(cfg.effective_build_channel())
                .to_owned(),
            installed_at: now_unix_secs(),
            xdg_registered: false,
            installed_icons: Vec::new(),
        },
    };
    write_install_receipt(staged_unpacked, &receipt)
}

/// Verifies that `<root>` is a writable, user-owned unpacked install directory (`0700`/`0755`/
/// `0775` UPG, zero world-write, non-symlink) inside a verified writable parent directory, and
/// that `<root>/bin/<package>` is a regular user-owned file. Returns the parent's `(dev, ino)`.
pub fn check_writable(root: &Path, cfg: &LinuxUpdateConfig) -> Result<(u64, u64), String> {
    if is_forbidden_prefix(root, cfg)
        && !super::install_cli::is_allowed_existing_legacy_xdg_install(root, cfg, None)
    {
        return Err(format!(
            "refusing system or reserved install root {}",
            root.display()
        ));
    }
    if has_user_data_sentinels(root, cfg) {
        return Err(format!(
            "refusing install root {} containing user data",
            root.display()
        ));
    }
    let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err("install root has no parent directory".into());
    };
    let root_name = root
        .file_name()
        .ok_or_else(|| "install root has no name".to_owned())?;
    let root_cname = dirfd::entry_name_cstring(root_name, "install root name")?;
    let bin_cname = dirfd::entry_name_cstring(OsStr::new(&cfg.package_name), "binary name")?;
    let uid = dirfd::effective_uid();

    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let parent_vdir = VerifiedDir::open_pinned(parent, parent_id, uid)?;
    let root_vdir = parent_vdir.open_subdir(&root_cname, uid)?;
    if root_vdir.is_noexec() {
        return Err(format!("{} is on a noexec mount", root.display()));
    }
    let bin_vdir = root_vdir.open_subdir(c"bin", uid)?;
    let bin_st = bin_vdir.stat_entry(&bin_cname).map_err(|e| {
        format!(
            "cannot inspect {}/bin/{}: {e}",
            root.display(),
            cfg.package_name
        )
    })?;
    if !bin_st.is_regular {
        return Err(format!(
            "{}/bin/{} is not a regular file",
            root.display(),
            cfg.package_name
        ));
    }
    if uid != 0 && bin_st.uid != uid {
        return Err(format!(
            "{}/bin/{} is owned by another user",
            root.display(),
            cfg.package_name
        ));
    }

    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe_str = format!(".rune-unpacked-probe-{}-{seq}", std::process::id());
    let probe_cname = dirfd::entry_name_cstring(OsStr::new(&probe_str), "probe file")?;
    let probe_file = parent_vdir
        .create_new_file(&probe_cname, 0o600)
        .map_err(|e| format!("{} is not writable ({e})", parent.display()))?;
    drop(probe_file);
    parent_vdir.unlink_entry(&probe_cname).ok();
    parent_vdir.verify_pinned(parent, parent_id, uid)?;
    Ok(parent_id)
}

/// Detects an unpacked user install when `exe` resolves to `<install_root>/bin/<package>`,
/// `<install_root>/install.json` exists (`schema == 1`), and `<install_root>` + its parent pass
/// `VerifiedDir` ownership and writability checks.
pub fn detect_unpacked(exe: &Path, cfg: &LinuxUpdateConfig) -> Option<(PathBuf, (u64, u64))> {
    let resolved = exe.canonicalize().ok().unwrap_or_else(|| exe.to_path_buf());
    if resolved.file_name() != Some(OsStr::new(&cfg.package_name)) {
        return None;
    }
    let bin_dir = resolved.parent()?;
    if bin_dir.file_name() != Some(OsStr::new("bin")) {
        return None;
    }
    let root = bin_dir.parent()?.to_path_buf();
    if is_forbidden_prefix(&root, cfg)
        && !super::install_cli::is_allowed_existing_legacy_xdg_install(&root, cfg, None)
    {
        return None;
    }
    let receipt = read_install_receipt(&root)?;
    if !cfg.receipt_matches_channel(&receipt.channel) {
        return None;
    }
    match check_writable(&root, cfg) {
        Ok(parent_id) => Some((root, parent_id)),
        Err(err) => {
            eprintln!(
                "updater: unpacked install {} is not writable ({err}); disabling in-place update",
                root.display()
            );
            None
        }
    }
}

/// Validates `<unpacked_dir>/bin/<package>` permissions, ELF64 host header, and `--version`
/// output (with `RUNE_STAGE_WARM=1` + optional legacy warm env) while warming any configured
/// `UpdaterConfig::extra_warm_binaries` in parallel (bounded 3 s timeout, always joined before
/// returning).
pub fn verify_staged_tree(
    unpacked_dir: &Path,
    stage_dir: &Path,
    cfg: &LinuxUpdateConfig,
    expected_version: &str,
    allow_any_channel: bool,
) -> Result<(), String> {
    let bin_path = unpacked_dir.join("bin").join(&cfg.package_name);
    let meta = fs::symlink_metadata(&bin_path)
        .map_err(|e| format!("staged binary missing ({}): {e}", bin_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "staged binary {} is not a regular file",
            bin_path.display()
        ));
    }
    let mode = appimage::sanitize_exec_mode(meta.mode());
    fs::set_permissions(&bin_path, Permissions::from_mode(mode))
        .map_err(|e| format!("could not set mode on staged binary: {e}"))?;

    let mut warm_handles = Vec::new();
    if cfg.updater.prewarm {
        for rel in &cfg.updater.extra_warm_binaries {
            if rel.is_empty() || Path::new(rel).is_absolute() || rel.contains("..") {
                continue;
            }
            let extra_path = unpacked_dir.join(rel);
            if let Ok(em) = fs::symlink_metadata(&extra_path)
                && !em.file_type().is_symlink()
                && em.is_file()
            {
                fs::set_permissions(
                    &extra_path,
                    Permissions::from_mode(appimage::sanitize_exec_mode(em.mode())),
                )
                .ok();
                let cwd = stage_dir.to_path_buf();
                let legacy = cfg.updater.legacy_env_prefix.clone();
                if let Ok(handle) = std::thread::Builder::new()
                    .name("updater-extra-warm".into())
                    .spawn(move || {
                        appimage::warm_optional_binary(
                            &extra_path,
                            &cwd,
                            legacy.as_deref(),
                            Duration::from_secs(3),
                        );
                    })
                {
                    warm_handles.push(handle);
                }
            }
        }
    }

    let res = appimage::probe_binary_version(
        &bin_path,
        stage_dir,
        cfg,
        expected_version,
        allow_any_channel,
    );
    for handle in warm_handles {
        handle.join().ok();
    }
    res
}

/// Unconditionally flushes `bin/<package>` and any present `extra_warm_binaries` via
/// `sync_file_range(SYNC_FILE_RANGE_WRITE)` + `fdatasync` before atomic promotion.
pub fn sync_tree_binaries(unpacked_dir: &Path, cfg: &LinuxUpdateConfig) -> Result<(), String> {
    let bin_path = unpacked_dir.join("bin").join(&cfg.package_name);
    sync_regular_file(&bin_path, "staged binary")?;
    for rel in &cfg.updater.extra_warm_binaries {
        if rel.is_empty() || Path::new(rel).is_absolute() || rel.contains("..") {
            continue;
        }
        let extra_path = unpacked_dir.join(rel);
        if fs::symlink_metadata(&extra_path)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
        {
            sync_regular_file(&extra_path, rel)?;
        }
    }
    Ok(())
}

fn sync_regular_file(path: &Path, label: &str) -> Result<(), String> {
    let f = File::open(path).map_err(|e| format!("could not open {label} for sync: {e}"))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    appimage::sync_file_range_write(&f, 0, len);
    f.sync_data()
        .map_err(|e| format!("fdatasync failed for {label}: {e}"))
}

pub(super) fn discover_source_share(exe: &Path) -> Option<(PathBuf, bool)> {
    if let Some(appdir) = rune_core::env::var_os("APPDIR").filter(|v| !v.is_empty()) {
        let cand = PathBuf::from(appdir).join("usr/share");
        if cand.is_dir() {
            return Some((cand, true));
        }
    }
    let bin_dir = exe.parent()?;
    if bin_dir.file_name() == Some(OsStr::new("bin")) {
        let cand = bin_dir.parent()?.join("share");
        if cand.is_dir() {
            return Some((cand, false));
        }
    }
    None
}

/// Copies a packaged `.desktop` into `<install_root>/share/applications/`, restoring
/// `Exec=<pkg> ` -> `Exec=/usr/bin/<pkg> ` when bootstrapped from an AppImage so the file stays
/// byte-identical to `.tar.zst` for first-update binary delta verification.
pub(super) fn copy_packaged_desktop(
    cloner: &super::clone::LinuxCloner,
    src: &Path,
    dst: &Path,
    pkg: &str,
    from_appdir: bool,
) -> Result<(), String> {
    if !from_appdir {
        let _ = copy_optional_file(cloner, src, dst, 0o644)?;
        return Ok(());
    }
    let Ok(meta) = fs::symlink_metadata(src) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(());
    }
    let raw = fs::read_to_string(src)
        .map_err(|e| format!("could not read packaged desktop {}: {e}", src.display()))?;
    let from_prefix = format!("Exec={pkg} ");
    let to_prefix = format!("Exec=/usr/bin/{pkg} ");
    let mut normalized = String::with_capacity(raw.len() + 16);
    for seg in raw.split_inclusive('\n') {
        if let Some(rest) = seg.strip_prefix(&from_prefix) {
            normalized.push_str(&to_prefix);
            normalized.push_str(rest);
        } else {
            normalized.push_str(seg);
        }
    }
    let dst_parent = dst
        .parent()
        .ok_or_else(|| "desktop file has no parent".to_owned())?;
    let dst_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "desktop file has invalid name".to_owned())?;
    xdg::write_file_atomic(dst_parent, dst_name, normalized.as_bytes(), 0o644)
}

pub(super) fn copy_optional_file(
    cloner: &super::clone::LinuxCloner,
    src: &Path,
    dst: &Path,
    mode: u32,
) -> Result<bool, String> {
    let Ok(meta) = fs::symlink_metadata(src) else {
        return Ok(false);
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(false);
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    cloner
        .copy_path_or_reflink(src, dst, Some(super::clone::sanitize_file_mode(mode)))
        .map_err(|e| format!("could not copy {} -> {}: {e}", src.display(), dst.display()))?;
    Ok(true)
}
