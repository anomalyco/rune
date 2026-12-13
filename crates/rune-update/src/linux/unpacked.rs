//! Universal unpacked Linux user install (`<prefix>/bin/<package>` + `install.json`), staging
//! verification, parallel `extra_warm_binaries` warming, unconditional `fdatasync`, and
//! `--install-linux` / `--uninstall-linux` CLI bootstrapper with user-data sentinel guards.

#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, Permissions};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::LinuxUpdateConfig;
use super::appimage;
use super::clone::{LinuxCloner, sanitize_file_mode};
use super::dirfd::{self, VerifiedDir};
use super::xdg;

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

fn now_unix_secs() -> u64 {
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
    let receipt = read_install_receipt(installed_root).unwrap_or_else(|| InstallReceipt {
        schema: INSTALL_SCHEMA,
        channel: cfg.updater.feed_channel.clone(),
        installed_at: now_unix_secs(),
        xdg_registered: false,
        installed_icons: Vec::new(),
    });
    write_install_receipt(staged_unpacked, &receipt)
}

/// Returns `true` when `dir` contains user/server data sentinels (`storage`, `opencode.sqlite*`,
/// `opencode.db*`, or any configured sentinel prefix/name).
pub fn has_user_data_sentinels(dir: &Path, cfg: &LinuxUpdateConfig) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if s == "storage" {
            return true;
        }
        if cfg
            .user_data_sentinels
            .iter()
            .any(|sent| !sent.is_empty() && (s == sent.as_str() || s.starts_with(sent.as_str())))
        {
            return true;
        }
    }
    false
}

/// Returns `true` when `prefix` is a reserved system, home, or XDG user-data directory.
pub fn is_forbidden_prefix(prefix: &Path, cfg: &LinuxUpdateConfig) -> bool {
    is_forbidden_prefix_in(prefix, cfg, None)
}

fn is_forbidden_prefix_in(
    prefix: &Path,
    cfg: &LinuxUpdateConfig,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> bool {
    if !prefix.is_absolute()
        || xdg::has_control_chars(prefix)
        || prefix
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        || prefix == Path::new("/")
        || prefix == Path::new("/usr")
        || prefix == Path::new("/usr/local")
    {
        return true;
    }
    let home = xdg_paths
        .map(|p| p.home.clone())
        .or_else(|| rune_core::env::var_os("HOME").map(PathBuf::from));
    if let Some(home) = home
        && (prefix == home || prefix == home.join(".local/share").join(&cfg.updater.app_slug))
    {
        return true;
    }
    let data_home = xdg_paths
        .map(|p| p.data_home.clone())
        .or_else(xdg::xdg_data_home);
    if let Some(data_home) = data_home
        && (prefix == data_home || prefix == data_home.join(&cfg.updater.app_slug))
    {
        return true;
    }
    false
}

fn resolve_prefix(
    prefix_override: Option<&Path>,
    cfg: &LinuxUpdateConfig,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> Result<PathBuf, String> {
    let prefix = match prefix_override {
        Some(p) if xdg::has_control_chars(p) => {
            return Err("install prefix must not contain control characters".into());
        }
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => std::env::current_dir()
            .map_err(|e| format!("could not resolve working directory: {e}"))?
            .join(p),
        None => match xdg_paths {
            Some(paths) => paths.default_install_prefix(&cfg.package_name),
            None => xdg::default_prefix(cfg)
                .ok_or_else(|| "could not resolve default install prefix".to_owned())?,
        },
    };
    if is_forbidden_prefix_in(&prefix, cfg, xdg_paths) {
        return Err(format!(
            "refusing unsafe or reserved install prefix {}",
            prefix.display()
        ));
    }
    Ok(prefix)
}

/// Verifies that `<root>` is a writable, user-owned unpacked install directory (`0700`/`0755`/
/// `0775` UPG, zero world-write, non-symlink) inside a verified writable parent directory, and
/// that `<root>/bin/<package>` is a regular user-owned file. Returns the parent's `(dev, ino)`.
pub fn check_writable(root: &Path, cfg: &LinuxUpdateConfig) -> Result<(u64, u64), String> {
    if is_forbidden_prefix(root, cfg) {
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
    if is_forbidden_prefix(&root, cfg) {
        return None;
    }
    read_install_receipt(&root)?;
    check_writable(&root, cfg)
        .ok()
        .map(|parent_id| (root, parent_id))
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

fn discover_source_share(exe: &Path) -> Option<(PathBuf, bool)> {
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
fn copy_packaged_desktop(
    cloner: &LinuxCloner,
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

fn copy_optional_file(
    cloner: &LinuxCloner,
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
        .copy_path_or_reflink(src, dst, Some(sanitize_file_mode(mode)))
        .map_err(|e| format!("could not copy {} -> {}: {e}", src.display(), dst.display()))?;
    Ok(true)
}

/// Bootstraps or updates an unpacked user install at `prefix_override` (default
/// `~/.local/lib/<pkg>` or `<XDG_DATA_HOME>/<pkg>-app`) from `source_exe` (default
/// `/proc/self/exe`).
pub fn install_linux(
    cfg: &LinuxUpdateConfig,
    prefix_override: Option<&Path>,
    source_exe: Option<&Path>,
    register_xdg: bool,
) -> Result<PathBuf, String> {
    install_linux_in(cfg, prefix_override, source_exe, register_xdg, None)
}

/// Same as [`install_linux`] with optional explicit [`xdg::XdgPaths`] (never touching real `$HOME`).
pub fn install_linux_in(
    cfg: &LinuxUpdateConfig,
    prefix_override: Option<&Path>,
    source_exe: Option<&Path>,
    register_xdg: bool,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> Result<PathBuf, String> {
    let prefix = resolve_prefix(prefix_override, cfg, xdg_paths)?;
    let parent = prefix
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "install prefix has no parent directory".to_owned())?;
    let prefix_name = prefix
        .file_name()
        .ok_or_else(|| "install prefix has no name".to_owned())?;
    let prefix_cname = dirfd::entry_name_cstring(prefix_name, "install prefix name")?;
    let uid = dirfd::effective_uid();

    fs::create_dir_all(parent)
        .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let parent_vdir = VerifiedDir::open_pinned(parent, parent_id, uid)?;

    let mut prev_installed_icons: Vec<String> = Vec::new();
    let existing_install = match parent_vdir.stat_entry(&prefix_cname) {
        Ok(st) => {
            if !st.is_dir || (uid != 0 && st.uid != uid) {
                return Err(format!(
                    "{} exists and is not a user-owned directory",
                    prefix.display()
                ));
            }
            let _ = parent_vdir.open_subdir(&prefix_cname, uid)?;
            if has_user_data_sentinels(&prefix, cfg) {
                return Err(format!(
                    "refusing to overwrite directory {} containing user/server data",
                    prefix.display()
                ));
            }
            let is_empty = fs::read_dir(&prefix)
                .map_err(|e| format!("cannot inspect {}: {e}", prefix.display()))?
                .next()
                .is_none();
            if !is_empty {
                let Some(prev) = read_install_receipt(&prefix) else {
                    return Err(format!(
                        "refusing to overwrite non-empty directory {} without a valid {INSTALL_RECEIPT_NAME}",
                        prefix.display()
                    ));
                };
                prev_installed_icons = prev.installed_icons;
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("cannot inspect {}: {e}", prefix.display())),
    };

    let exe_raw = match source_exe {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe()
            .map_err(|e| format!("cannot resolve current executable: {e}"))?,
    };
    let exe_real = exe_raw.canonicalize().unwrap_or(exe_raw);
    appimage::validate_elf64_host_header(&exe_real, "source executable")?;

    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_name = format!(
        ".{}.install-{}-{seq}",
        prefix_name.to_string_lossy(),
        std::process::id()
    );
    let stage_cname = dirfd::entry_name_cstring(OsStr::new(&stage_name), "install stage dir")?;
    let stage_dir = parent.join(&stage_name);
    let mut db = DirBuilder::new();
    db.mode(0o755);
    db.create(&stage_dir)
        .map_err(|e| format!("could not create install staging dir: {e}"))?;

    let cloner = LinuxCloner::new();
    let pkg = &cfg.package_name;
    let populate = (|| -> Result<(), String> {
        let bin_dir = stage_dir.join("bin");
        fs::create_dir_all(&bin_dir).map_err(|e| format!("could not create bin dir: {e}"))?;
        let dst_bin = bin_dir.join(pkg);
        cloner
            .copy_path_or_reflink(&exe_real, &dst_bin, Some(0o755))
            .map_err(|e| format!("could not copy executable into {}: {e}", dst_bin.display()))?;

        if let Some((src_share, from_appdir)) = discover_source_share(&exe_real) {
            for rel in &cfg.updater.extra_warm_binaries {
                if let Some(sub) = rel.strip_prefix("share/")
                    && !sub.contains("..")
                {
                    let _ = copy_optional_file(
                        &cloner,
                        &src_share.join(sub),
                        &stage_dir.join("share").join(sub),
                        0o755,
                    )?;
                }
            }
            for rel in &cfg.extra_share_files {
                if !rel.is_empty() && !Path::new(rel).is_absolute() && !rel.contains("..") {
                    let _ = copy_optional_file(
                        &cloner,
                        &src_share.join(rel),
                        &stage_dir.join("share").join(rel),
                        0o644,
                    )?;
                }
            }
            let src_apps = src_share.join("applications");
            if src_apps.is_dir()
                && let Ok(entries) = fs::read_dir(&src_apps)
            {
                let dst_apps = stage_dir.join("share/applications");
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy().ends_with(".desktop") {
                        copy_packaged_desktop(
                            &cloner,
                            &entry.path(),
                            &dst_apps.join(name),
                            pkg,
                            from_appdir,
                        )?;
                    }
                }
            }
            for &size in ICON_SIZES {
                let rel = format!("icons/hicolor/{size}x{size}/apps/{pkg}.png");
                let _ = copy_optional_file(
                    &cloner,
                    &src_share.join(&rel),
                    &stage_dir.join("share").join(&rel),
                    0o644,
                )?;
            }
            let src_doc = src_share.join("doc").join(pkg);
            if src_doc.is_dir()
                && let Ok(entries) = fs::read_dir(&src_doc)
            {
                let dst_doc = stage_dir.join("share/doc").join(pkg);
                for entry in entries.flatten() {
                    let _ = copy_optional_file(
                        &cloner,
                        &entry.path(),
                        &dst_doc.join(entry.file_name()),
                        0o644,
                    )?;
                }
            }
        }

        let receipt = InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: cfg.updater.feed_channel.clone(),
            installed_at: now_unix_secs(),
            xdg_registered: false,
            installed_icons: prev_installed_icons.clone(),
        };
        write_install_receipt(&stage_dir, &receipt)?;
        sync_tree_binaries(&stage_dir, cfg)?;
        Ok(())
    })();

    if let Err(e) = populate {
        fs::remove_dir_all(&stage_dir).ok();
        return Err(e);
    }

    if existing_install {
        match parent_vdir.exchange_with(&stage_cname, &parent_vdir, &prefix_cname) {
            Ok(()) => {
                parent_vdir.sync().ok();
                fs::remove_dir_all(&stage_dir).ok();
            }
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
                ) =>
            {
                let bak_name = format!(
                    ".{}.rollback-{}.bak",
                    prefix_name.to_string_lossy(),
                    std::process::id()
                );
                let bak_cname = dirfd::entry_name_cstring(OsStr::new(&bak_name), "install backup")?;
                let bak_path = parent.join(&bak_name);
                fs::remove_dir_all(&bak_path).ok();
                parent_vdir
                    .rename_entry(&prefix_cname, &bak_cname)
                    .map_err(|err| {
                        fs::remove_dir_all(&stage_dir).ok();
                        format!("could not move existing install aside: {err}")
                    })?;
                if let Err(err) = parent_vdir.rename_entry(&stage_cname, &prefix_cname) {
                    let rb = parent_vdir.rename_entry(&bak_cname, &prefix_cname);
                    fs::remove_dir_all(&stage_dir).ok();
                    return match rb {
                        Ok(()) => Err(format!("could not move new install into place: {err}")),
                        Err(rbe) => Err(format!(
                            "could not move new install into place ({err}); rollback also failed ({rbe})"
                        )),
                    };
                }
                parent_vdir.sync().ok();
                fs::remove_dir_all(&bak_path).ok();
            }
            Err(e) => {
                fs::remove_dir_all(&stage_dir).ok();
                return Err(format!("could not replace existing install: {e}"));
            }
        }
    } else if let Err(e) = parent_vdir.rename_entry(&stage_cname, &prefix_cname) {
        fs::remove_dir_all(&stage_dir).ok();
        return Err(format!(
            "could not finalize install at {}: {e}",
            prefix.display()
        ));
    } else {
        parent_vdir.sync().ok();
    }

    xdg::install_local_bin_symlink(&prefix, cfg, xdg_paths.map(|p| p.local_bin.as_path()))?;
    if register_xdg {
        let outcome = match xdg_paths {
            Some(p) => xdg::refresh_xdg_registration_in(
                &prefix,
                &prev_installed_icons,
                cfg,
                &p.data_home,
                xdg::DEFAULT_XDG_CACHE_TIMEOUT,
            )?,
            None => xdg::refresh_xdg_registration(&prefix, &prev_installed_icons, cfg)?,
        };
        let final_receipt = InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: cfg.updater.feed_channel.clone(),
            installed_at: now_unix_secs(),
            xdg_registered: outcome.xdg_registered,
            installed_icons: outcome.installed_icons,
        };
        write_install_receipt(&prefix, &final_receipt)?;
    }
    Ok(prefix)
}

/// Cleanly removes an unpacked user install at `prefix_override` strictly after verifying
/// ownership, absence of user/server data, and `<prefix>/install.json`, removing only the managed
/// `~/.local/bin/<pkg>` symlink, managed `.desktop`, and icons recorded in `install.json`.
pub fn uninstall_linux(
    cfg: &LinuxUpdateConfig,
    prefix_override: Option<&Path>,
) -> Result<(), String> {
    uninstall_linux_in(cfg, prefix_override, None)
}

/// Same as [`uninstall_linux`] with optional explicit [`xdg::XdgPaths`] (never touching real `$HOME`).
pub fn uninstall_linux_in(
    cfg: &LinuxUpdateConfig,
    prefix_override: Option<&Path>,
    xdg_paths: Option<&xdg::XdgPaths>,
) -> Result<(), String> {
    let prefix = resolve_prefix(prefix_override, cfg, xdg_paths)?;
    if has_user_data_sentinels(&prefix, cfg) {
        return Err(format!(
            "refusing to uninstall {}: directory contains user/server data",
            prefix.display()
        ));
    }
    let parent = prefix
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "install prefix has no parent directory".to_owned())?;
    let prefix_name = prefix
        .file_name()
        .ok_or_else(|| "install prefix has no name".to_owned())?;
    let prefix_cname = dirfd::entry_name_cstring(prefix_name, "install prefix name")?;
    let uid = dirfd::effective_uid();

    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let parent_vdir = VerifiedDir::open_pinned(parent, parent_id, uid)?;
    let _root_vdir = parent_vdir.open_subdir(&prefix_cname, uid)?;
    let Some(receipt) = read_install_receipt(&prefix) else {
        return Err(format!(
            "refusing to uninstall {}: missing or foreign {INSTALL_RECEIPT_NAME}",
            prefix.display()
        ));
    };

    xdg::remove_local_bin_symlink(&prefix, cfg, xdg_paths.map(|p| p.local_bin.as_path()));
    xdg::remove_xdg_registration(
        &prefix,
        &receipt,
        cfg,
        xdg_paths.map(|p| p.data_home.as_path()),
    );
    fs::remove_dir_all(&prefix)
        .map_err(|e| format!("could not remove {}: {e}", prefix.display()))?;
    parent_vdir.sync().ok();
    Ok(())
}
