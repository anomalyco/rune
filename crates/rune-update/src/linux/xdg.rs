//! XDG desktop entry, hicolor icon registration, two-pass FreeDesktop `Exec=` escaping, and
//! atomic `~/.local/bin/<package>` symlink management for unpacked Linux user installs.
//!
//! Writes `X-Rune-Managed=true` (or configured `managed_desktop_marker`) and recognizes both
//! current and legacy managed markers (e.g. `X-OpenCode-Managed=true` / `X-OpenCode-Prefix=`)
//! while refusing to overwrite unmanaged user `.desktop` files, icons, or `~/.local/bin` entries.

#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

use rune_core::time::now;

use super::LinuxUpdateConfig;
use super::clone::LinuxCloner;
use super::detect::resolve_trusted_binary;
use super::dirfd::{self, VerifiedDir};
use super::unpacked::{
    ICON_SIZES, INSTALL_SEQ, InstallReceipt, read_install_receipt, write_install_receipt,
};

pub const DEFAULT_XDG_CACHE_TIMEOUT: Duration = Duration::from_secs(3);

/// Explicit user XDG directory paths (avoids mutating real `$HOME` / `$XDG_DATA_HOME` in tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdgPaths {
    pub home: PathBuf,
    pub data_home: PathBuf,
    pub local_bin: PathBuf,
}

impl XdgPaths {
    /// Resolves paths from `$HOME` and `$XDG_DATA_HOME`.
    pub fn from_env() -> Option<Self> {
        let home = rune_core::env::var_os("HOME").map(PathBuf::from)?;
        if !home.is_absolute() {
            return None;
        }
        let data_home = xdg_data_home()?;
        let local_bin = home.join(".local/bin");
        Some(Self {
            home,
            data_home,
            local_bin,
        })
    }

    /// Constructs isolated sandbox XDG paths rooted under `root`.
    pub fn from_root(root: &Path) -> Self {
        Self {
            home: root.to_path_buf(),
            data_home: root.join(".local/share"),
            local_bin: root.join(".local/bin"),
        }
    }

    /// Computes the default unpacked install prefix (`<home>/.local/lib/<package_name>`) strictly
    /// isolated from `$XDG_DATA_HOME`, `$XDG_CONFIG_HOME`, `$XDG_STATE_HOME`, and `$XDG_CACHE_HOME`.
    pub fn default_install_prefix(&self, package_name: &str) -> PathBuf {
        self.home.join(".local/lib").join(package_name)
    }
}

/// Outcome of refreshing XDG `.desktop` and hicolor icons for an unpacked install.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XdgRefreshOutcome {
    pub xdg_registered: bool,
    pub installed_icons: Vec<String>,
}

/// Resolves `<XDG_DATA_HOME>` (absolute env override, else `$HOME/.local/share`).
pub fn xdg_data_home() -> Option<PathBuf> {
    if let Some(raw) = rune_core::env::var_os("XDG_DATA_HOME") {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            return Some(p);
        }
    }
    let home = rune_core::env::var_os("HOME").map(PathBuf::from)?;
    home.is_absolute().then(|| home.join(".local/share"))
}

/// Default unpacked install prefix (`$HOME/.local/lib/<package_name>`) isolated from user/server
/// data directories (`$XDG_DATA_HOME`, `$XDG_CONFIG_HOME`, `$XDG_STATE_HOME`, `$XDG_CACHE_HOME`).
pub fn default_prefix(cfg: &LinuxUpdateConfig) -> Option<PathBuf> {
    let home = rune_core::env::var_os("HOME").map(PathBuf::from)?;
    home.is_absolute()
        .then(|| home.join(".local/lib").join(&cfg.package_name))
}

/// Default user CLI symlink directory: `$HOME/.local/bin`.
pub fn local_bin_dir() -> Option<PathBuf> {
    let home = rune_core::env::var_os("HOME").map(PathBuf::from)?;
    home.is_absolute().then(|| home.join(".local/bin"))
}

pub(super) fn write_file_atomic(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    mode: u32,
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.tmp-{}-{seq}", std::process::id()));
    if let Err(e) = fs::write(&tmp, bytes) {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not write {}: {e}", tmp.display()));
    }
    if let Err(e) = fs::set_permissions(&tmp, Permissions::from_mode(mode)) {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not chmod {}: {e}", tmp.display()));
    }
    if let Err(e) = fs::rename(&tmp, dir.join(name)) {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not persist {name}: {e}"));
    }
    Ok(())
}

/// Returns `true` when `path` contains any ASCII control byte (`< 0x20` or `0x7f`).
pub fn has_control_chars(path: &Path) -> bool {
    path.as_os_str()
        .as_bytes()
        .iter()
        .any(|&b| b < 0x20 || b == 0x7f)
}

/// Escapes a Desktop Entry string value (`\` -> `\\`, rejecting raw control chars).
fn escape_desktop_string(raw: &str) -> Result<String, String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("desktop entry value must not contain control characters".into());
    }
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        if ch == '\\' {
            out.push_str("\\\\");
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

/// Two-pass FreeDesktop Desktop Entry Specification `Exec=` argument escaping:
/// 0. Rejects ASCII control characters (`< 0x20` or `0x7f`).
/// 1. Escapes `%` -> `%%` (field-code protection), and when any reserved Exec character is
///    present, wraps in `"..."` escaping `"`, `` ` ``, `$`, and `\` with `\`.
/// 2. Applies Desktop Entry `string`-value escaping (`\` -> `\\`) so the `.desktop` parser's
///    first pass yields the exact quoted `Exec=` token.
pub fn quote_desktop_exec(path: &Path) -> Result<String, String> {
    if has_control_chars(path) {
        return Err("desktop Exec path must not contain control characters".into());
    }
    let s = path.to_string_lossy();
    let needs_quote = s.bytes().any(|b| {
        matches!(
            b,
            b' ' | b'\t'
                | b'\n'
                | b'"'
                | b'\''
                | b'\\'
                | b'>'
                | b'<'
                | b'~'
                | b'|'
                | b'&'
                | b';'
                | b'$'
                | b'*'
                | b'?'
                | b'#'
                | b'('
                | b')'
                | b'`'
        )
    });
    let mut pass1 = String::with_capacity(s.len() + 8);
    if needs_quote {
        pass1.push('"');
    }
    for ch in s.chars() {
        if ch == '%' {
            pass1.push_str("%%");
        } else if needs_quote && matches!(ch, '"' | '`' | '$' | '\\') {
            pass1.push('\\');
            pass1.push(ch);
        } else {
            pass1.push(ch);
        }
    }
    if needs_quote {
        pass1.push('"');
    }
    escape_desktop_string(&pass1)
}

pub fn desktop_entry_content(prefix: &Path, cfg: &LinuxUpdateConfig) -> Result<String, String> {
    let exe = prefix.join("bin").join(&cfg.package_name);
    let exec_escaped = quote_desktop_exec(&exe)?;
    let prefix_escaped = escape_desktop_string(&prefix.to_string_lossy())?;
    let app_name = escape_desktop_string(&cfg.updater.app_name)?;
    let scheme = escape_desktop_string(&cfg.url_scheme)?;
    let wm_class = escape_desktop_string(&cfg.wm_class)?;
    let pkg = escape_desktop_string(&cfg.package_name)?;
    let managed_marker = escape_desktop_string(&cfg.managed_desktop_marker)?;
    let prefix_key = escape_desktop_string(&cfg.desktop_prefix_key)?;
    let mut out = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={app_name}\n\
         Exec={exec_escaped} %U\n\
         Icon={pkg}\n\
         StartupWMClass={wm_class}\n\
         Categories=Development;\n\
         Terminal=false\n\
         MimeType=x-scheme-handler/{scheme};\n\
         {managed_marker}\n\
         {prefix_key}={prefix_escaped}\n"
    );
    for marker in &cfg.legacy_desktop_markers {
        let trimmed = marker.trim();
        if !trimmed.is_empty() && trimmed != cfg.managed_desktop_marker {
            out.push_str(&escape_desktop_string(trimmed)?);
            out.push('\n');
        }
    }
    for key in &cfg.legacy_desktop_prefix_keys {
        let trimmed = key.trim();
        if !trimmed.is_empty() && trimmed != cfg.desktop_prefix_key {
            out.push_str(&escape_desktop_string(trimmed)?);
            out.push('=');
            out.push_str(&prefix_escaped);
            out.push('\n');
        }
    }
    Ok(out)
}

/// Returns `true` when `desktop_path` is a user-owned regular non-symlink `.desktop` file bearing
/// either `cfg.managed_desktop_marker` or any configured legacy marker (e.g.
/// `X-OpenCode-Managed=true`) and matching `prefix` if a prefix key is recorded.
pub fn desktop_owned_by_prefix(
    desktop_path: &Path,
    prefix: &Path,
    cfg: &LinuxUpdateConfig,
    uid: u32,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(desktop_path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || (uid != 0 && meta.uid() != uid) {
        return false;
    }
    let Ok(text) = fs::read_to_string(desktop_path) else {
        return false;
    };
    let has_managed = text.lines().any(|l| {
        let trimmed = l.trim();
        trimmed == cfg.managed_desktop_marker
            || cfg.legacy_desktop_markers.iter().any(|m| trimmed == m)
    });
    if !has_managed {
        return false;
    }
    let Ok(escaped_prefix) = escape_desktop_string(&prefix.to_string_lossy()) else {
        return false;
    };
    let mut prefix_keys: Vec<&str> = Vec::with_capacity(1 + cfg.legacy_desktop_prefix_keys.len());
    prefix_keys.push(cfg.desktop_prefix_key.as_str());
    for k in &cfg.legacy_desktop_prefix_keys {
        prefix_keys.push(k.as_str());
    }

    let mut found_prefix_key = false;
    let mut matched_prefix = false;
    for line in text.lines() {
        let trimmed = line.trim();
        for key in &prefix_keys {
            if let Some(val) = trimmed.strip_prefix(key).and_then(|s| s.strip_prefix('=')) {
                found_prefix_key = true;
                if val == escaped_prefix {
                    matched_prefix = true;
                }
            }
        }
    }
    !found_prefix_key || matched_prefix
}

/// Installs/updates the user XDG `<wm_class>.desktop` entry and hicolor icons from `<prefix>`
/// into `<XDG_DATA_HOME>/applications/` and `<XDG_DATA_HOME>/icons/hicolor/` without overwriting
/// any pre-existing unmanaged `.desktop` file or unmanaged icon, then refreshes desktop caches
/// with a strict 3-second deadline.
pub fn refresh_xdg_registration(
    prefix: &Path,
    prev_installed_icons: &[String],
    cfg: &LinuxUpdateConfig,
) -> Result<XdgRefreshOutcome, String> {
    refresh_xdg_registration_with_timeout(
        prefix,
        prev_installed_icons,
        cfg,
        DEFAULT_XDG_CACHE_TIMEOUT,
    )
}

/// Same as [`refresh_xdg_registration`] with an explicit cache-tool timeout.
pub fn refresh_xdg_registration_with_timeout(
    prefix: &Path,
    prev_installed_icons: &[String],
    cfg: &LinuxUpdateConfig,
    cache_timeout: Duration,
) -> Result<XdgRefreshOutcome, String> {
    let Some(data_home) = xdg_data_home() else {
        return Err("could not resolve XDG_DATA_HOME or HOME".into());
    };
    refresh_xdg_registration_in(prefix, prev_installed_icons, cfg, &data_home, cache_timeout)
}

/// Refreshes XDG `.desktop` and hicolor icons strictly inside an explicit `data_home` directory.
pub fn refresh_xdg_registration_in(
    prefix: &Path,
    prev_installed_icons: &[String],
    cfg: &LinuxUpdateConfig,
    data_home: &Path,
    cache_timeout: Duration,
) -> Result<XdgRefreshOutcome, String> {
    let uid = dirfd::effective_uid();
    let apps_dir = data_home.join("applications");
    let desktop_name = format!("{}.desktop", cfg.wm_class);
    let desktop_path = apps_dir.join(&desktop_name);

    let xdg_registered = if fs::symlink_metadata(&desktop_path).is_ok()
        && !desktop_owned_by_prefix(&desktop_path, prefix, cfg, uid)
    {
        eprintln!(
            "updater: refusing to overwrite unmanaged desktop entry {}",
            desktop_path.display()
        );
        false
    } else {
        let content = desktop_entry_content(prefix, cfg)?;
        write_file_atomic(&apps_dir, &desktop_name, content.as_bytes(), 0o644)?;
        true
    };

    let cloner = LinuxCloner::new();
    let src_icons = prefix.join("share/icons/hicolor");
    let dst_icons = data_home.join("icons/hicolor");
    let mut installed_icons: Vec<String> = Vec::new();
    for &size in ICON_SIZES {
        let rel = format!("{size}x{size}/apps/{}.png", cfg.package_name);
        let src = src_icons.join(&rel);
        if !fs::symlink_metadata(&src).is_ok_and(|m| !m.file_type().is_symlink() && m.is_file()) {
            continue;
        }
        let dst = dst_icons.join(&rel);
        let dst_str = dst.to_string_lossy().into_owned();
        let was_ours = prev_installed_icons.iter().any(|p| p == &dst_str);
        if fs::symlink_metadata(&dst).is_ok() && !was_ours {
            eprintln!(
                "updater: refusing to overwrite unmanaged icon {}",
                dst.display()
            );
            continue;
        }
        let Some(dst_parent) = dst.parent() else {
            continue;
        };
        fs::create_dir_all(dst_parent).ok();
        let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dst_parent.join(format!(
            ".{}.png.tmp-{}-{seq}",
            cfg.package_name,
            std::process::id()
        ));
        if cloner.copy_path_or_reflink(&src, &tmp, Some(0o644)).is_ok() {
            if fs::rename(&tmp, &dst).is_ok() {
                installed_icons.push(dst_str);
            } else {
                fs::remove_file(&tmp).ok();
            }
        }
    }

    if xdg_registered || !installed_icons.is_empty() {
        update_desktop_caches(data_home, cache_timeout);
    }
    Ok(XdgRefreshOutcome {
        xdg_registered,
        installed_icons,
    })
}

/// Best-effort off-critical-path XDG refresh run by `--apply-update` strictly after `'R'` arrives
/// (or after install-on-quit swap) when `<prefix>/install.json` has `xdg_registered: true`.
pub fn refresh_xdg_if_registered(prefix: &Path, cfg: &LinuxUpdateConfig) {
    let Some(mut receipt) = read_install_receipt(prefix) else {
        return;
    };
    if !receipt.xdg_registered {
        return;
    }
    if let Ok(outcome) = refresh_xdg_registration(prefix, &receipt.installed_icons, cfg)
        && (outcome.installed_icons != receipt.installed_icons
            || outcome.xdg_registered != receipt.xdg_registered)
    {
        receipt.xdg_registered = outcome.xdg_registered;
        receipt.installed_icons = outcome.installed_icons;
        write_install_receipt(prefix, &receipt).ok();
    }
}

pub(super) fn remove_xdg_registration(
    prefix: &Path,
    receipt: &InstallReceipt,
    cfg: &LinuxUpdateConfig,
    data_home_override: Option<&Path>,
) {
    let owned_dh;
    let data_home = match data_home_override {
        Some(p) => p,
        None => match xdg_data_home() {
            Some(p) => {
                owned_dh = p;
                owned_dh.as_path()
            }
            None => return,
        },
    };
    let uid = dirfd::effective_uid();
    let desktop_path = data_home
        .join("applications")
        .join(format!("{}.desktop", cfg.wm_class));
    let mut removed_any = false;
    if desktop_owned_by_prefix(&desktop_path, prefix, cfg, uid) {
        fs::remove_file(&desktop_path).ok();
        removed_any = true;
    }

    let icons_root = data_home.join("icons/hicolor");
    let expected_icons: Vec<PathBuf> = ICON_SIZES
        .iter()
        .map(|size| icons_root.join(format!("{size}x{size}/apps/{}.png", cfg.package_name)))
        .collect();
    for icon_str in &receipt.installed_icons {
        let icon = Path::new(icon_str);
        if !expected_icons.iter().any(|allowed| allowed == icon) {
            continue;
        }
        if fs::symlink_metadata(icon).is_ok_and(|m| {
            !m.file_type().is_symlink() && m.is_file() && (uid == 0 || m.uid() == uid)
        }) {
            fs::remove_file(icon).ok();
            removed_any = true;
        }
    }
    if removed_any {
        update_desktop_caches(data_home, DEFAULT_XDG_CACHE_TIMEOUT);
    }
}

fn run_bounded(bin: &Path, args: &[&OsStr], timeout: Duration) {
    let Ok(mut child) = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if now() >= deadline {
                    child.kill().ok();
                    child.wait().ok();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn update_desktop_caches(data_home: &Path, timeout: Duration) {
    let apps = data_home.join("applications");
    if apps.is_dir()
        && let Some(bin) = resolve_trusted_binary("update-desktop-database")
    {
        run_bounded(&bin, &[OsStr::new("-q"), apps.as_os_str()], timeout);
    }
    let icons = data_home.join("icons/hicolor");
    if icons.is_dir()
        && let Some(bin) = resolve_trusted_binary("gtk-update-icon-cache")
            .or_else(|| resolve_trusted_binary("gtk4-update-icon-cache"))
    {
        run_bounded(
            &bin,
            &[
                OsStr::new("-q"),
                OsStr::new("-t"),
                OsStr::new("-f"),
                icons.as_os_str(),
            ],
            timeout,
        );
    }
}

pub(super) fn install_local_bin_symlink(
    prefix: &Path,
    cfg: &LinuxUpdateConfig,
    local_bin_override: Option<&Path>,
) -> Result<(), String> {
    let owned_bin;
    let bin_dir = match local_bin_override {
        Some(p) => p,
        None => match local_bin_dir() {
            Some(p) => {
                owned_bin = p;
                owned_bin.as_path()
            }
            None => return Ok(()),
        },
    };
    let uid = dirfd::effective_uid();
    fs::create_dir_all(bin_dir)
        .map_err(|e| format!("could not create {}: {e}", bin_dir.display()))?;
    let bin_parent_id = dirfd::check_parent_dir(bin_dir, uid)?;
    let _bin_vdir = VerifiedDir::open_pinned(bin_dir, bin_parent_id, uid)?;

    let link_path = bin_dir.join(&cfg.package_name);
    let target = prefix.join("bin").join(&cfg.package_name);
    if let Ok(meta) = fs::symlink_metadata(&link_path) {
        let ours = meta.file_type().is_symlink()
            && fs::read_link(&link_path).ok().as_deref() == Some(target.as_path());
        if !ours {
            eprintln!(
                "updater: refusing to overwrite unmanaged CLI entry {}",
                link_path.display()
            );
            return Ok(());
        }
    }
    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_link = bin_dir.join(format!(
        ".{}.link-{}-{seq}",
        cfg.package_name,
        std::process::id()
    ));
    fs::remove_file(&tmp_link).ok();
    symlink(&target, &tmp_link)
        .map_err(|e| format!("could not create symlink {}: {e}", tmp_link.display()))?;
    if let Err(e) = fs::rename(&tmp_link, &link_path) {
        fs::remove_file(&tmp_link).ok();
        return Err(format!(
            "could not install symlink {}: {e}",
            link_path.display()
        ));
    }
    Ok(())
}

pub(super) fn remove_local_bin_symlink(
    prefix: &Path,
    cfg: &LinuxUpdateConfig,
    local_bin_override: Option<&Path>,
) {
    let owned_bin;
    let bin_dir = match local_bin_override {
        Some(p) => p,
        None => match local_bin_dir() {
            Some(p) => {
                owned_bin = p;
                owned_bin.as_path()
            }
            None => return,
        },
    };
    let link_path = bin_dir.join(&cfg.package_name);
    let Ok(meta) = fs::symlink_metadata(&link_path) else {
        return;
    };
    if !meta.file_type().is_symlink() {
        return;
    }
    let expected = prefix.join("bin").join(&cfg.package_name);
    if fs::read_link(&link_path).ok().as_deref() == Some(expected.as_path()) {
        fs::remove_file(&link_path).ok();
    }
}
fn parse_prefix_args(allow_no_xdg: bool) -> Result<(Option<PathBuf>, bool), String> {
    let mut prefix: Option<PathBuf> = None;
    let mut register_xdg = true;
    let mut it = std::env::args_os().skip(2);
    while let Some(arg_os) = it.next() {
        let Some(arg) = arg_os.to_str() else {
            return Err("invalid non-UTF-8 argument".into());
        };
        if arg == "--prefix" {
            let val = it
                .next()
                .ok_or_else(|| "--prefix requires a directory path".to_owned())?;
            prefix = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--prefix=") {
            if val.is_empty() {
                return Err("--prefix requires a non-empty directory path".into());
            }
            prefix = Some(PathBuf::from(val));
        } else if allow_no_xdg && arg == "--no-xdg" {
            register_xdg = false;
        } else {
            return Err(format!("unknown argument: {arg}"));
        }
    }
    Ok((prefix, register_xdg))
}

/// CLI entrypoint for `--install-linux [--prefix <dir>] [--no-xdg]`.
pub fn run_install_cli(cfg: &LinuxUpdateConfig) -> i32 {
    let (prefix, register_xdg) = match parse_prefix_args(true) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!(
                "error: {e}\nusage: {} --install-linux [--prefix <dir>] [--no-xdg]",
                cfg.package_name
            );
            return 2;
        }
    };
    match super::unpacked::install_linux(cfg, prefix.as_deref(), None, register_xdg) {
        Ok(installed) => {
            println!(
                "Installed {} to {}",
                cfg.updater.app_name,
                installed.display()
            );
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// CLI entrypoint for `--uninstall-linux [--prefix <dir>]`.
pub fn run_uninstall_cli(cfg: &LinuxUpdateConfig) -> i32 {
    let (prefix, _) = match parse_prefix_args(false) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!(
                "error: {e}\nusage: {} --uninstall-linux [--prefix <dir>]",
                cfg.package_name
            );
            return 2;
        }
    };
    match super::unpacked::uninstall_linux(cfg, prefix.as_deref()) {
        Ok(()) => {
            let target = prefix
                .or_else(|| default_prefix(cfg))
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            println!("Uninstalled {} from {target}", cfg.updater.app_name);
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}
/// Intercepts `--apply-update`, `--install-linux`, and `--uninstall-linux` early in `main` before
/// GUI/storage initialization.
pub fn run_if_asked(data_dir: impl FnOnce() -> Option<PathBuf>) {
    run_if_asked_with_digest(data_dir, None, &crate::crypto::ShaDigestProvider);
}

/// Intercepts `--apply-update`, `--install-linux`, and `--uninstall-linux` using an explicit
/// [`LinuxUpdateConfig`].
pub fn run_if_asked_with_config(
    data_dir: impl FnOnce() -> Option<PathBuf>,
    cfg: &LinuxUpdateConfig,
) {
    run_if_asked_with_digest(data_dir, Some(cfg), &crate::crypto::ShaDigestProvider);
}

/// Like [`run_if_asked_with_config`], forwarding `digest` to the `--apply-update` supervisor.
pub fn run_if_asked_with_digest(
    data_dir: impl FnOnce() -> Option<PathBuf>,
    cfg: Option<&LinuxUpdateConfig>,
    digest: &dyn crate::crypto::DigestProvider,
) {
    let first = std::env::args().nth(1);
    match first.as_deref() {
        Some("--apply-update") => {
            std::process::exit(super::supervisor::run_with_digest(data_dir(), cfg, digest))
        }
        Some("--install-linux") => match cfg {
            Some(c) => std::process::exit(run_install_cli(c)),
            None => {
                let default_cfg = LinuxUpdateConfig::from_supervisor_env("");
                std::process::exit(run_install_cli(&default_cfg));
            }
        },
        Some("--uninstall-linux") => match cfg {
            Some(c) => std::process::exit(run_uninstall_cli(c)),
            None => {
                let default_cfg = LinuxUpdateConfig::from_supervisor_env("");
                std::process::exit(run_uninstall_cli(&default_cfg));
            }
        },
        _ => {}
    }
}
